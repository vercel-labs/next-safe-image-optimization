//! Shrink-on-load for JPEG: when the image is about to be shrunk enough, zune-jpeg's reduced IDCT
//! decodes it at 1/2, 1/4, or 1/8 of its size, straight from the DCT coefficients, so the
//! full-size image is never reconstructed, upsampled, or color converted. libvips does the same
//! for sharp (`fastShrinkOnLoad`, on by default), and so does `Bun.Image`.
//!
//! This follows sharp exactly, because the output's dimensions depend on it: [`crate::ops::resize`]
//! computes them from the reduced image, like sharp does, so the reduction factor and the reduced
//! size both have to be libvips's. That's also why only these three ratios are used, though
//! zune-jpeg has every `n/8`.
//!
//! In zune-jpeg 0.5.17, the reduced IDCT is scalar and the full-size one uses SIMD, so decoding at
//! half size is slightly slower than at full size (see `packages/bench/README.md`). It's still
//! used, for sharp's dimensions. A quarter and an eighth are much faster.
//!
//! The header (dimensions, orientation, and ICC profile) still comes from `image`'s decoder, which
//! uses the same zune-jpeg, so this only replaces its `read_image`, with the same options.

use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};
use zune_jpeg::JpegDecoder;
use zune_jpeg::JpegScale;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::error::{Error, Result};

/// How many times smaller to decode, given the smaller of the resize's two shrink factors (see
/// [`crate::ops::load_shrink`]). 1 means full size. Like sharp's (with `fastShrinkOnLoad`): the
/// largest factor that leaves the image at least as large as the output, but one step smaller
/// when the shrink's integer part is the factor itself, which sharp does to avoid "known libjpeg
/// rounding errors". So a 2x shrink decodes at full size, and a 4x one at half size.
pub fn shrink_factor(shrink: f64) -> u32 {
    let factor = [8, 4, 2]
        .into_iter()
        .find(|&factor| shrink >= f64::from(factor))
        .unwrap_or(1);
    if factor > 1 && shrink.trunc() == f64::from(factor) {
        factor / 2
    } else {
        factor
    }
}

fn scale(factor: u32) -> Option<JpegScale> {
    match factor {
        2 => Some(JpegScale::Half),
        4 => Some(JpegScale::Quarter),
        8 => Some(JpegScale::Eighth),
        _ => None,
    }
}

/// Like `image`'s `to_supported_color_space`: anything else (CMYK, YCCK, etc.) is converted to RGB.
fn output_colorspace(input: ColorSpace) -> ColorSpace {
    match input {
        ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA => input,
        _ => ColorSpace::RGB,
    }
}

/// Decodes at `1 / factor` of the image's size on each axis, rounded down like libvips (whose
/// libjpeg rounds up, but it drops the last, partial row and column). Returns `None` for images
/// the reduced IDCT doesn't support (lossless JPEG, and images whose height is only given after
/// the first scan), which are decoded at full size instead.
pub fn decode_reduced(input: &[u8], factor: u32) -> Result<Option<DynamicImage>> {
    let Some(scale) = scale(factor) else {
        return Ok(None);
    };
    // The same options as `image`'s decoder.
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(input), options);
    decoder.decode_headers().map_err(decode_error)?;
    let colorspace = output_colorspace(decoder.input_colorspace().expect("headers were decoded"));
    decoder.set_options(decoder.options().jpeg_set_out_colorspace(colorspace));
    let (Some((width, _)), Some(len)) = (
        decoder.scaled_dimensions(scale),
        decoder.scaled_output_buffer_size(scale),
    ) else {
        return Ok(None);
    };
    // The memory limit bounds this (the worker exits if it exceeds it).
    let mut pixels = vec![0; len];
    decoder
        .decode_scaled_into(scale, &mut pixels)
        .map_err(decode_error)?;

    let (coded_width, coded_height) = decoder.dimensions().expect("headers were decoded");
    let factor = factor as usize;
    // At least one pixel, though `shrink_factor` never reduces an axis below the output's size.
    let (cropped_width, cropped_height) = (
        (coded_width / factor).max(1),
        (coded_height / factor).max(1),
    );
    crop_top_left(
        &mut pixels,
        colorspace.num_components(),
        width,
        (cropped_width, cropped_height),
    );

    // JPEG dimensions are at most 65535, so neither conversion can fail.
    let (width, height) = (cropped_width as u32, cropped_height as u32);
    let image = match colorspace {
        ColorSpace::Luma => GrayImage::from_raw(width, height, pixels).map(DynamicImage::from),
        ColorSpace::LumaA => GrayAlphaImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::RGB => RgbImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::RGBA => RgbaImage::from_raw(width, height, pixels).map(Into::into),
        _ => unreachable!("output_colorspace only returns these"),
    };
    image
        .map(Some)
        .ok_or_else(|| Error::Internal("reduced JPEG output has the wrong size".into()))
}

/// Crops packed pixels `width` wide to their top-left `cropped` corner, in place.
fn crop_top_left(
    pixels: &mut Vec<u8>,
    channels: usize,
    width: usize,
    (cropped_width, cropped_height): (usize, usize),
) {
    let (row, cropped_row) = (width * channels, cropped_width * channels);
    if row != cropped_row {
        for y in 1..cropped_height {
            pixels.copy_within(y * row..y * row + cropped_row, y * cropped_row);
        }
    }
    pixels.truncate(cropped_row * cropped_height);
}

fn decode_error(err: zune_jpeg::errors::DecodeErrors) -> Error {
    Error::Decode(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_factors() {
        for (shrink, factor) in [
            (0.5, 1),
            (1.0, 1),
            (2.0, 1),
            (2.99, 1),
            (3.0, 2),
            (4.0, 2),
            (4.99, 2),
            (5.0, 4),
            (8.99, 4),
            (9.0, 8),
            (100.0, 8),
        ] {
            assert_eq!(shrink_factor(shrink), factor, "shrink {shrink}");
        }
    }

    /// A JPEG with a horizontal gradient, encoded with the same encoder as our output.
    fn gradient(width: u16, height: u16) -> Vec<u8> {
        let pixels: Vec<u8> = (0..height)
            .flat_map(|_| (0..width).flat_map(|x| [(x * 255 / (width - 1)) as u8, 128, 64]))
            .collect();
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 95)
            .encode(&pixels, width, height, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        out
    }

    #[test]
    fn decodes_at_reduced_size() {
        let input = gradient(203, 101);
        for factor in [2, 4, 8] {
            let image = decode_reduced(&input, factor).unwrap().unwrap().to_rgb8();
            // Rounded down.
            assert_eq!(image.dimensions(), (203 / factor, 101 / factor));
            // Still the same gradient.
            let row = image.rows().nth(image.height() as usize / 2).unwrap();
            for (x, pixel) in row.enumerate() {
                let center = (x as f64 + 0.5) * f64::from(factor);
                let expected = (center * 255.0 / 202.0) as i32;
                assert!(
                    (i32::from(pixel[0]) - expected).abs() <= 6,
                    "factor {factor}, x {x}: {} vs {expected}",
                    pixel[0]
                );
            }
        }
    }

    #[test]
    fn crops_in_place() {
        let mut pixels: Vec<u8> = (0..12).collect();
        crop_top_left(&mut pixels, 2, 3, (2, 1));
        assert_eq!(pixels, [0, 1, 2, 3]);
        let mut pixels: Vec<u8> = (0..12).collect();
        crop_top_left(&mut pixels, 1, 4, (3, 3));
        assert_eq!(pixels, [0, 1, 2, 4, 5, 6, 8, 9, 10]);
    }

    #[test]
    fn full_size_is_not_reduced() {
        let input = gradient(16, 16);
        assert!(decode_reduced(&input, 1).unwrap().is_none());
    }
}
