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
    /// Only if the worker can load the system's libavif (see `Pool.outputFormats()`).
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

pub fn encode(img: DynamicImage, spec: &OutputSpec, limits: &Limits) -> Result<Encoded> {
    let (width, height) = (img.width(), img.height());
    let (data, channels) = match spec {
        OutputSpec::Jpeg(spec) => jpeg::encode(img, spec)?,
        OutputSpec::Png(spec) => png::encode(&img, spec)?,
        OutputSpec::Webp(spec) => webp::encode(img, spec)?,
        OutputSpec::Gif(spec) => gif::encode(img, spec)?,
        OutputSpec::Avif(spec) => avif::encode(img, spec, limits)?,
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
    let premultiply = |c: u8, a: u8| {
        // Round c * a / 255 using operations that fit in 16-bit SIMD lanes.
        let biased = u16::from(c) * u16::from(a) + 128;
        ((biased + (biased >> 8)) >> 8) as u8
    };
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
        return Err(Error::Encode(format!(
            "{format} images can be at most {max}x{max}, got {}x{}",
            img.width(),
            img.height()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_rounds_premultiplied_channels_to_nearest() {
        let rgba = image::RgbaImage::from_fn(256, 256, |color, alpha| {
            let color = color as u8;
            image::Rgba([
                color,
                color.wrapping_add(85),
                color.wrapping_add(170),
                alpha as u8,
            ])
        });
        let flattened = flatten(rgba.clone().into());
        for (rgb, rgba) in flattened.as_rgb8().unwrap().pixels().zip(rgba.pixels()) {
            let [r, g, b, a] = rgba.0;
            let expected = [r, g, b].map(|c| ((u32::from(c) * u32::from(a) + 127) / 255) as u8);
            assert_eq!(rgb.0, expected);
        }
    }
}
