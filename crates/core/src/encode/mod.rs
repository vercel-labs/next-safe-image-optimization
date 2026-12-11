//! Encoders. Encoders only ever see pixel buffers that we produced, so they aren't sandboxed.
//! Metadata (EXIF, ICC, etc.) is never written: output is always untagged sRGB.

mod avif;
mod gif;
mod jpeg;
mod png;
mod webp;

use image::DynamicImage;
use serde::{Deserialize, Serialize};
use typeshare_annotation::typeshare;

pub use self::avif::AvifSpec;
pub use self::gif::GifSpec;
pub use self::jpeg::JpegSpec;
pub use self::png::PngSpec;
pub use self::webp::WebpSpec;
use crate::error::{Error, Result};
use crate::limits::Limits;

#[typeshare]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Jpeg,
    Png,
    Webp,
    Gif,
    /// Only if the worker can load the system's libavif (see `Pool.capabilities()`).
    Avif,
}

#[derive(Clone, Debug)]
pub enum OutputSpec {
    Jpeg(JpegSpec),
    Png(PngSpec),
    Webp(WebpSpec),
    Gif(GifSpec),
    Avif(AvifSpec),
}

impl OutputSpec {
    pub fn format(&self) -> OutputFormat {
        match self {
            OutputSpec::Jpeg(_) => OutputFormat::Jpeg,
            OutputSpec::Png(_) => OutputFormat::Png,
            OutputSpec::Webp(_) => OutputFormat::Webp,
            OutputSpec::Gif(_) => OutputFormat::Gif,
            OutputSpec::Avif(_) => OutputFormat::Avif,
        }
    }
}

pub struct Encoded {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub channels: u8,
}

/// Roughly how many bytes the C encoders (libwebp, mozjpeg, and libavif with libaom) allocate, on top
/// of the image itself and their output. They allocate with `malloc`, so the worker's allocator
/// doesn't count it, and `limitProcessMemoryBytes` isn't enforced everywhere. The other encoders
/// are Rust, so the allocator limits them. Measured with peak RSS on noisy images (16 MP for libwebp
/// and mozjpeg, rounded up).
fn c_encoder_bytes(img: &DynamicImage, spec: &OutputSpec) -> u64 {
    let (width, height) = (u64::from(img.width()), u64::from(img.height()));
    let gray = matches!(img.color(), image::ColorType::L8 | image::ColorType::La8);
    let bytes_per_pixel = match spec {
        // Its ARGB copy, plus YUV planes for lossy. Lossless needs hash chains and backward
        // references. Lossy alpha is compressed losslessly, with more memory at higher efforts.
        OutputSpec::Webp(spec) if spec.lossless || spec.near_lossless => 42,
        OutputSpec::Webp(spec) if img.color().has_alpha() => {
            if spec.effort <= 4 {
                32
            } else {
                44
            }
        }
        OutputSpec::Webp(_) => 10,
        // Trellis quantization keeps the whole image's DCT coefficients. Scan optimization also
        // buffers each candidate scan, which grows with quality.
        OutputSpec::Jpeg(spec) if spec.mozjpeg => {
            if gray {
                12
            } else {
                16
            }
        }
        // libavif's YUV planes, its copy of the output, and libaom's frame buffers, which have
        // borders: a 65536x1 image needs about as much as 65536x64, and a 64x64 one 5 MiB. Alpha
        // (a second, monochrome AV1 image) adds little, and so does effort. libaom needs fewer
        // bytes per pixel as images grow, so this is up to 15% low around 4 MP, and 15% (4:4:4) to
        // 35% high at 16 MP. With more threads, libaom needs a little more for each (and each one's
        // 1 MiB stack counts against `RLIMIT_DATA`), and some more for the image (measured: 9 MiB
        // more for 2 threads at 16 MP, and 17 MiB more for 8).
        OutputSpec::Avif(spec) => {
            let bytes_per_pixel = if !gray && (spec.lossless || !spec.subsample) {
                36
            } else {
                24
            };
            let threads = u64::from(crate::sandbox::sandbox().max_threads_per_image);
            let thread_bytes = if threads > 1 {
                (width * height).saturating_add((threads - 1) * AVIF_THREAD_BYTES)
            } else {
                0
            };
            return (width + AVIF_BORDER)
                .saturating_mul(height + AVIF_BORDER)
                .saturating_mul(bytes_per_pixel)
                .saturating_add(AVIF_FIXED_BYTES)
                .saturating_add(thread_bytes);
        }
        _ => 0,
    };
    (width * height).saturating_mul(bytes_per_pixel)
}

/// What fits the measurements, not libaom's actual borders, which depend on its version.
const AVIF_BORDER: u64 = 128;
const AVIF_FIXED_BYTES: u64 = 8 * 1024 * 1024;
/// For each thread besides the calling one.
const AVIF_THREAD_BYTES: u64 = 2 * 1024 * 1024;

pub fn encode(img: DynamicImage, spec: &OutputSpec, limits: &Limits) -> Result<Encoded> {
    let (width, height) = (img.width(), img.height());
    limits.check_alloc(c_encoder_bytes(&img, spec))?;
    let (data, channels) = match spec {
        OutputSpec::Jpeg(spec) => jpeg::encode(img, spec)?,
        OutputSpec::Png(spec) => png::encode(&img, spec)?,
        OutputSpec::Webp(spec) => webp::encode(img, spec)?,
        OutputSpec::Gif(spec) => gif::encode(img, spec)?,
        OutputSpec::Avif(spec) => avif::encode(img, spec)?,
    };
    Ok(Encoded {
        data,
        width,
        height,
        channels,
    })
}

/// Composites onto black and drops the alpha channel, like sharp/libvips does for formats without
/// alpha. Compositing onto black is the same as premultiplying.
fn flatten(img: DynamicImage) -> DynamicImage {
    let premultiply = |c: u8, a: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
    match img {
        DynamicImage::ImageRgba8(img) => {
            let mut out = image::RgbImage::new(img.width(), img.height());
            for (dst, src) in out.pixels_mut().zip(img.pixels()) {
                let [r, g, b, a] = src.0;
                dst.0 = [premultiply(r, a), premultiply(g, a), premultiply(b, a)];
            }
            out.into()
        }
        DynamicImage::ImageLumaA8(img) => {
            let mut out = image::GrayImage::new(img.width(), img.height());
            for (dst, src) in out.pixels_mut().zip(img.pixels()) {
                let [l, a] = src.0;
                dst.0 = [premultiply(l, a)];
            }
            out.into()
        }
        img => img,
    }
}

fn check_dimensions(img: &DynamicImage, max: u32, format: &str) -> Result<()> {
    if img.width() > max || img.height() > max {
        return Err(Error::LimitExceeded(format!(
            "{format} images can be at most {max}x{max}, got {}x{}",
            img.width(),
            img.height()
        )));
    }
    Ok(())
}
