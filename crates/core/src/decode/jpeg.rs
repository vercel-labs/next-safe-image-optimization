//! Reduced-size JPEG decoding, matching sharp's default shrink-on-load (`fastShrinkOnLoad: true`):
//! when a JPEG is about to be shrunk by 3x or more, zune-jpeg's reduced IDCT decodes it straight to
//! 1/2, 1/4, or 1/8 of its size, so the full-size pixels never exist.
//!
//! `image` doesn't expose reduced-IDCT decoding, so this calls zune-jpeg directly (the same crate
//! and version that `image` uses, adding no decoder). The header (dimensions, orientation, ICC
//! profile) and full-size decoding still go through `image`'s decoder.

use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;
use zune_jpeg::errors::DecodeErrors;

use crate::error::{Error, Result};

pub use zune_jpeg::JpegScale;

/// The ratio of `scale`, as a float.
pub fn ratio(scale: JpegScale) -> f64 {
    scale.numerator() as f64 / scale.denominator() as f64
}

/// Reduced-IDCT scale matching sharp's default (`fastShrinkOnLoad: true`) shrink-on-load
/// thresholds (`src/pipeline.cc`), given how much the image will shrink on its least-shrunk axis:
/// 1/8 at >= 9x, 1/4 at >= 5x, 1/2 at >= 3x, and `None` (full size) below 3x.
///
/// sharp computes this as the largest of 8, 4, and 2 that's <= `shrink`, halved when
/// `trunc(shrink)` equals it, which always leaves at least 9/8 = 1.125x for the resampler.
/// zune-jpeg also supports the other `n/8` ratios, which libvips (and so sharp) doesn't use.
pub fn choose_scale(shrink: f64) -> Option<JpegScale> {
    if !shrink.is_finite() {
        return None;
    }
    if shrink >= 9.0 {
        Some(JpegScale::Eighth)
    } else if shrink >= 5.0 {
        Some(JpegScale::Quarter)
    } else if shrink >= 3.0 {
        Some(JpegScale::Half)
    } else {
        None
    }
}

/// Decodes `input` at `scale`, with the same color handling as `image`'s JPEG decoder (CMYK and
/// other color spaces become RGB). Returns `None` if zune-jpeg can't decode this image at a reduced
/// size (lossless JPEG, or a height that's only declared after the first scan), so that the caller
/// decodes it at full size instead.
pub fn decode_scaled(input: &[u8], scale: JpegScale) -> Result<Option<DynamicImage>> {
    // The same options as `image`'s decoder: it doesn't set zune-jpeg's dimension limits, and
    // neither do we (`Limits::check_input_pixels` already ran, on the full size).
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(input), options);
    decoder.decode_headers().map_err(decode_error)?;
    let in_color = decoder.input_colorspace().expect("headers were decoded");
    // Like `image`'s `to_supported_color_space`.
    let out_color = match in_color {
        ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA => in_color,
        _ => ColorSpace::RGB,
    };
    decoder.set_options(decoder.options().jpeg_set_out_colorspace(out_color));

    let (Some((width, height)), Some(len)) = (
        decoder.scaled_dimensions(scale),
        decoder.scaled_output_buffer_size(scale),
    ) else {
        return Ok(None);
    };
    let mut pixels = vec![0; len];
    decoder
        .decode_scaled_into(scale, &mut pixels)
        .map_err(decode_error)?;

    // JPEG dimensions are u16, so scaled dimensions always fit in u32.
    let (width, height) = (width as u32, height as u32);
    let image: Option<DynamicImage> = match out_color {
        ColorSpace::RGB => RgbImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::RGBA => RgbaImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::Luma => GrayImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::LumaA => GrayAlphaImage::from_raw(width, height, pixels).map(Into::into),
        _ => unreachable!("the output color space is one of the four above"),
    };
    image
        .map(Some)
        .ok_or_else(|| Error::Internal("reduced JPEG output has the wrong length".into()))
}

/// Like `image`'s mapping of zune-jpeg's errors (`ImageError::from_jpeg`), then ours.
fn decode_error(err: DecodeErrors) -> Error {
    match err {
        DecodeErrors::Unsupported(desc) => Error::UnsupportedInputFormat(format!("{desc:?}")),
        DecodeErrors::LargeDimensions(_) => Error::InputPixelsExceeded(err.to_string()),
        err => Error::Decode(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use jpeg_encoder::{ColorType, Encoder};

    use super::*;

    fn encode(width: u16, height: u16, color: ColorType) -> Vec<u8> {
        let channels = match color {
            ColorType::Luma => 1,
            _ => 3,
        };
        let pixels: Vec<u8> = (0..usize::from(width) * usize::from(height) * channels)
            .map(|i| (i % 251) as u8)
            .collect();
        let mut out = Vec::new();
        Encoder::new(&mut out, 90)
            .encode(&pixels, width, height, color)
            .unwrap();
        out
    }

    #[test]
    fn rounds_reduced_sizes_up() {
        for (color, expected) in [
            (ColorType::Rgb, image::ColorType::Rgb8),
            (ColorType::Luma, image::ColorType::L8),
        ] {
            let input = encode(1001, 667, color);
            for scale in [
                JpegScale::Eighth,
                JpegScale::Quarter,
                JpegScale::ThreeEighths,
                JpegScale::Half,
                JpegScale::FiveEighths,
                JpegScale::ThreeQuarters,
                JpegScale::SevenEighths,
            ] {
                let image = decode_scaled(&input, scale).unwrap().unwrap();
                let (n, d) = (scale.numerator() as u32, scale.denominator() as u32);
                assert_eq!(
                    (image.width(), image.height()),
                    ((1001 * n).div_ceil(d), (667 * n).div_ceil(d)),
                    "{scale:?}"
                );
                assert_eq!(image.color(), expected);
            }
        }
    }

    #[test]
    fn rejects_corrupt_input() {
        let mut input = encode(64, 64, ColorType::Rgb);
        input.truncate(20);
        assert!(matches!(
            decode_scaled(&input, JpegScale::Half),
            Err(Error::Decode(_))
        ));
    }

    #[test]
    fn matches_sharp_shrink_on_load() {
        let cases = [
            (f64::NAN, None),
            (0.5, None),
            (1.0, None),
            (2.0, None),
            (2.99, None),
            (3.0, Some(JpegScale::Half)),
            (3.99, Some(JpegScale::Half)),
            // Halved, because it equals the shrink rounded down.
            (4.0, Some(JpegScale::Half)),
            (4.6875, Some(JpegScale::Half)),
            (5.0, Some(JpegScale::Quarter)),
            (7.99, Some(JpegScale::Quarter)),
            (8.0, Some(JpegScale::Quarter)),
            (8.99, Some(JpegScale::Quarter)),
            (9.0, Some(JpegScale::Eighth)),
            (1000.0, Some(JpegScale::Eighth)),
        ];
        for (shrink, expected) in cases {
            assert_eq!(choose_scale(shrink), expected, "{shrink}");
        }
    }

    /// A literal port of sharp's JPEG shrink-on-load selection (`src/pipeline.cc`, with its default
    /// `fastShrinkOnLoad: true`), so `choose_scale`'s thresholds are checked against sharp's own
    /// algorithm rather than only restated.
    fn sharp_jpeg_shrink_on_load(shrink: f64) -> i32 {
        let factor = 1;
        let mut jpeg_shrink_on_load = 1;
        if shrink >= f64::from(8 * factor) {
            jpeg_shrink_on_load = 8;
        } else if shrink >= f64::from(4 * factor) {
            jpeg_shrink_on_load = 4;
        } else if shrink >= f64::from(2 * factor) {
            jpeg_shrink_on_load = 2;
        }
        // "Lower shrink-on-load for known libjpeg rounding errors". C++'s `static_cast<int>`
        // truncates toward zero, like Rust's `as`.
        if jpeg_shrink_on_load > 1 && shrink as i32 == jpeg_shrink_on_load {
            jpeg_shrink_on_load /= 2;
        }
        jpeg_shrink_on_load
    }

    #[test]
    fn agrees_with_sharps_algorithm() {
        // Every hundredth from 0 to 20, plus the values just below each threshold.
        let shrinks = (0..=2000)
            .map(|i| f64::from(i) / 100.0)
            .chain([2.0, 3.0, 4.0, 5.0, 8.0, 9.0].map(|t: f64| t.next_down()));
        for shrink in shrinks {
            let ours = choose_scale(shrink).map_or(1, |scale| {
                i32::try_from(scale.denominator() / scale.numerator()).unwrap()
            });
            assert_eq!(ours, sharp_jpeg_shrink_on_load(shrink), "{shrink}");
        }
    }
}
