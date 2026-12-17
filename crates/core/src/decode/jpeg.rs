//! Reduced-size JPEG decoding, like sharp's shrink-on-load: when a JPEG is about to be shrunk by 5x
//! or more, zune-jpeg's reduced IDCT decodes it straight to 1/4 or 1/8 of its size, so the
//! full-size pixels never exist. See [`choose_scale`] for why there's no 1/2.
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

/// The reduced-IDCT scale to decode at, given how much the image will shrink on its least-shrunk
/// axis: 1/8 at >= 9x, 1/4 at >= 5x, and `None` (full size) below 5x.
///
/// These are sharp's default (`fastShrinkOnLoad: true`) thresholds for 1/8 and 1/4 (`pipeline.cc`:
/// the largest of 8, 4, and 2 that's <= `shrink`, halved when `trunc(shrink)` equals it), so the
/// resampler is always left at least 9/8 = 1.125x.
///
/// sharp also decodes at 1/2 from 3x, but we don't. zune-jpeg's reduced IDCTs are scalar, while
/// its full-size 8x8 IDCT (and upsampling) uses SIMD (AVX2, NEON). The 1x1 and 2x2 kernels skip
/// enough work to win anyway, but the scalar 4x4 kernel costs about as much as the SIMD 8x8 one it
/// replaces: decoding and resizing a 3000x2000 JPEG at 1/2 took about 10% longer than at full size
/// (x86-64, AVX2). It also leaves less of the shrink to the resampler's better filter. Revisit if
/// zune-jpeg vectorizes its reduced IDCTs. zune-jpeg also supports the other `n/8` ratios, which
/// are scalar too, and which libvips doesn't use.
pub fn choose_scale(shrink: f64) -> Option<JpegScale> {
    if !shrink.is_finite() {
        return None;
    }
    if shrink >= 9.0 {
        Some(JpegScale::Eighth)
    } else if shrink >= 5.0 {
        Some(JpegScale::Quarter)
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
}
