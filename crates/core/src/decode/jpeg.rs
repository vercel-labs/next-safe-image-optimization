//! Reduced-size JPEG decoding (like libvips's shrink-on-load): when the image is about to be
//! shrunk by 8x or more, zune-jpeg's reduced IDCT decodes it straight to 1/4 or 1/8 of its size,
//! so the full-size pixels never exist. The header (dimensions, orientation, ICC profile) still comes from
//! `image`'s decoder, and full-size decoding still goes through it.
//!
//! zune-jpeg is the same crate (and version) that `image` uses, so this adds no decoder.

use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;
use zune_jpeg::errors::DecodeErrors;

use crate::error::{Error, Result};

pub use zune_jpeg::JpegScale;

/// After the reduced IDCT, the resampler still shrinks the image by at least this much. The reduced
/// IDCT keeps each 8x8 block's lowest frequencies, which is a good low-pass filter, but on its own
/// it's a box-like reduction: leaving at least a 2x shrink to the caller's kernel (Lanczos 3, by
/// default) keeps the output's quality the same as from a full-size decode. This matches sharp with
/// `fastShrinkOnLoad: false`. Its default (`true`) picks the largest of 8, 4, and 2 that's at most
/// the shrink, halving it only if it equals the shrink rounded down, so as little as about 1.1x can
/// be left over (a 9x shrink loads at 1/8).
const MIN_REMAINING_SHRINK: f64 = 2.0;

/// The ratios we decode at, smallest first. zune-jpeg supports every `n/8`, but its reduced IDCTs are
/// scalar, while its full-size IDCT and upsampling use SIMD. Measured on x86_64
/// (AVX2), decoding a 3000x2000 4:2:0 JPEG and resizing it with Lanczos 3 takes about 19 ms at
/// full size, 9 ms at 1/8, 15 ms at 1/4, 17-18 ms at 3/8 (within noise of full size), 21 ms at 1/2,
/// and 37-67 ms at 5/8 to 7/8. So only 1/8 and 1/4 are faster. Revisit this when zune-jpeg's reduced
/// IDCT gets SIMD.
const SCALES: [JpegScale; 2] = [JpegScale::Eighth, JpegScale::Quarter];

/// The ratio of `scale`, as a float.
pub fn ratio(scale: JpegScale) -> f64 {
    scale.numerator() as f64 / scale.denominator() as f64
}

/// The smallest of [`SCALES`] that still leaves [`MIN_REMAINING_SHRINK`], given how much the image
/// will shrink on its least-shrunk axis (1 or less if it won't shrink at all). `None` for full size,
/// which is any shrink under 8x.
pub fn choose_scale(shrink: f64) -> Option<JpegScale> {
    if !shrink.is_finite() {
        return None;
    }
    SCALES
        .into_iter()
        .find(|&scale| shrink * ratio(scale) >= MIN_REMAINING_SHRINK)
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

    // At most 65535 * 7 / 8 on each axis, so these can't fail.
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
    fn leaves_a_2x_shrink() {
        assert_eq!(choose_scale(f64::NAN), None);
        assert_eq!(choose_scale(0.5), None);
        assert_eq!(choose_scale(1.0), None);
        assert_eq!(choose_scale(4.6875), None);
        assert_eq!(choose_scale(7.9), None);
        assert_eq!(choose_scale(8.0), Some(JpegScale::Quarter));
        assert_eq!(choose_scale(15.9), Some(JpegScale::Quarter));
        assert_eq!(choose_scale(16.0), Some(JpegScale::Eighth));
        assert_eq!(choose_scale(1000.0), Some(JpegScale::Eighth));
        for shrink in [8.0, 10.0, 16.0, 100.0] {
            let scale = choose_scale(shrink).unwrap();
            assert!(shrink * ratio(scale) >= MIN_REMAINING_SHRINK);
        }
    }
}
