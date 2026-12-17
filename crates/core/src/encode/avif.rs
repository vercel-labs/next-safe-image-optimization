//! AVIF via the system's libavif (C, with libaom), loaded at runtime by `nsio-avif-encode`. The
//! worker loads it at startup (`init_avif`), before its sandbox is on. Decoding never uses it (see
//! `decode/avif.rs`).

use image::DynamicImage;
use nsio_avif_encode::{Image, Layout, Options, Subsampling};

use crate::encode::check_dimensions;
use crate::error::{Error, Result};
use crate::limits::Limits;

#[derive(Clone, Debug)]
pub struct AvifSpec {
    /// 1-100
    pub quality: u8,
    /// 0 (fastest) to 9 (slowest).
    pub effort: u8,
    /// 4:2:0 instead of 4:4:4.
    pub subsample: bool,
    pub lossless: bool,
    /// libavif's `maxThreads`, at least 1.
    pub threads: u8,
}

impl Default for AvifSpec {
    fn default() -> Self {
        // Same as sharp.
        Self {
            quality: 50,
            effort: 4,
            subsample: false,
            lossless: false,
            threads: 1,
        }
    }
}

/// AV1's largest frame.
const MAX_DIMENSION: u32 = 65536;

/// Roughly how many bytes libavif (with libaom) allocates, on top of the image itself and its
/// output. Only on macOS and Windows, where `ExitOnOom` enforces the memory limit: libavif is loaded
/// at runtime, so its `malloc` calls aren't redirected to the worker's allocator like libwebp's and
/// mozjpeg's (see `alloc.c`). On Linux, `RLIMIT_DATA` covers it. Measured with peak RSS on noisy
/// images.
///
/// libavif's YUV planes, its copy of the output, and libaom's frame buffers, which have borders: a
/// 65536x1 image needs about as much as 65536x64, and a 64x64 one 5 MiB. Alpha (a second,
/// monochrome AV1 image) adds little, and so does effort. libaom needs fewer bytes per pixel as
/// images grow, so this is up to 15% low around 4 MP, and 15% (4:4:4) to 35% high at 16 MP.
/// Threads (with tiles) add about 10%, and 2 MiB each.
#[cfg(not(any(target_os = "linux", target_os = "wasi")))]
fn libavif_bytes(img: &DynamicImage, spec: &AvifSpec) -> u64 {
    let (width, height) = (u64::from(img.width()), u64::from(img.height()));
    let gray = matches!(img.color(), image::ColorType::L8 | image::ColorType::La8);
    let bytes_per_pixel = if !gray && (spec.lossless || !spec.subsample) {
        36
    } else {
        24
    };
    let bytes = (width + AVIF_BORDER)
        .saturating_mul(height + AVIF_BORDER)
        .saturating_mul(bytes_per_pixel)
        .saturating_add(AVIF_FIXED_BYTES);
    if spec.threads > 1 {
        bytes
            .saturating_add(bytes / 10)
            .saturating_add(u64::from(spec.threads) * AVIF_THREAD_BYTES)
    } else {
        bytes
    }
}

/// What fits the measurements, not libaom's actual borders, which depend on its version.
#[cfg(not(any(target_os = "linux", target_os = "wasi")))]
const AVIF_BORDER: u64 = 128;
#[cfg(not(any(target_os = "linux", target_os = "wasi")))]
const AVIF_FIXED_BYTES: u64 = 8 * 1024 * 1024;
#[cfg(not(any(target_os = "linux", target_os = "wasi")))]
const AVIF_THREAD_BYTES: u64 = 2 * 1024 * 1024;

pub fn encode(img: DynamicImage, spec: &AvifSpec, limits: &Limits) -> Result<(Vec<u8>, u8)> {
    let avif = nsio_avif_encode::status()
        .as_ref()
        .map_err(|err| Error::UnsupportedOutputFormat(format!("AVIF: {err}")))?;
    check_dimensions(&img, MAX_DIMENSION, "AVIF")?;
    #[cfg(not(any(target_os = "linux", target_os = "wasi")))]
    {
        let needed =
            libavif_bytes(&img, spec).saturating_add(crate::alloc::allocated_bytes() as u64);
        limits.check_alloc(needed)?;
    }
    #[cfg(any(target_os = "linux", target_os = "wasi"))]
    let _ = limits;
    let layout = match img {
        DynamicImage::ImageLuma8(_) => Layout::Gray,
        DynamicImage::ImageLumaA8(_) => Layout::GrayAlpha,
        DynamicImage::ImageRgb8(_) => Layout::Rgb,
        _ => Layout::Rgba,
    };
    let image = Image {
        width: img.width(),
        height: img.height(),
        layout,
        pixels: img.as_bytes(),
    };
    let options = Options {
        quality: spec.quality,
        effort: spec.effort,
        subsampling: if spec.subsample {
            Subsampling::Yuv420
        } else {
            Subsampling::Yuv444
        },
        lossless: spec.lossless,
        threads: spec.threads,
    };
    let data = avif
        .encode(&image, &options)
        .map_err(|err| Error::Encode(err.to_string()))?;
    Ok((data, layout.channels() as u8))
}
