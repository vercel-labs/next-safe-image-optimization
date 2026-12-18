//! JPEG decoding via `zune-jpeg` directly, without `image`'s `JpegDecoder` wrapper (which copies
//! the input into a `Vec<u8>` and re-parses headers for dimensions, EXIF, ICC, and decoding).
//!
//! When a JPEG is about to be shrunk by 5x or more, zune-jpeg's reduced IDCT decodes it straight
//! to 1/4 or 1/8 of its size, so the full-size pixels never exist. See [`choose_scale`] for why
//! there's no 1/2.

use image::metadata::Orientation;
use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::errors::DecodeErrors;
use zune_jpeg::{JpegDecoder, JpegScale};

use crate::decode::{Header, InputFormat};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::ops::Reduced;

pub struct Jpeg<'a> {
    decoder: JpegDecoder<ZCursor<&'a [u8]>>,
    width: u32,
    height: u32,
    out_color: ColorSpace,
}

impl<'a> Jpeg<'a> {
    pub fn parse(input: &'a [u8], limits: &Limits) -> Result<Self> {
        // Don't set zune-jpeg's dimension limits (`Limits::check_input_pixels` checks them below).
        let options = DecoderOptions::default()
            .set_strict_mode(false)
            .set_max_width(usize::MAX)
            .set_max_height(usize::MAX);
        let mut decoder = JpegDecoder::new_with_options(ZCursor::new(input), options);
        decoder.decode_headers().map_err(decode_error)?;
        let (width, height) = decoder.dimensions().expect("headers were decoded");
        // JPEG dimensions are u16, so they always fit in u32.
        let (width, height) = (width as u32, height as u32);
        limits.check_input_pixels(width, height)?;

        let in_color = decoder.input_colorspace().expect("headers were decoded");
        // Match `image`'s `to_supported_color_space`: CMYK and other color spaces become RGB.
        let out_color = match in_color {
            ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA => in_color,
            _ => ColorSpace::RGB,
        };
        decoder.set_options(decoder.options().jpeg_set_out_colorspace(out_color));

        Ok(Jpeg {
            decoder,
            width,
            height,
            out_color,
        })
    }

    pub fn header(&self) -> Header {
        let orientation = self
            .decoder
            .exif()
            .and_then(|exif| Orientation::from_exif_chunk(exif))
            .unwrap_or(Orientation::NoTransforms);
        Header {
            format: InputFormat::Jpeg,
            width: self.width,
            height: self.height,
            has_alpha: self.out_color.has_alpha(),
            orientation,
            icc_profile: self.decoder.icc_profile(),
        }
    }

    pub fn decode(mut self, shrink: f64) -> Result<(DynamicImage, Option<Reduced>)> {
        if let Some(scale) = choose_scale(shrink)
            && let Some(image) = self.decode_scaled(scale)?
        {
            let reduced = Reduced {
                width: self.width,
                height: self.height,
                ratio: ratio(scale),
            };
            return Ok((image, Some(reduced)));
        }
        let len = self
            .decoder
            .output_buffer_size()
            .ok_or_else(|| Error::Decode("JPEG output size overflows".into()))?;
        let mut pixels = vec![0; len];
        self.decoder
            .decode_into(&mut pixels)
            .map_err(decode_error)?;
        let image = into_image(self.out_color, self.width, self.height, pixels)?;
        Ok((image, None))
    }

    /// Decodes at a reduced IDCT `scale`. Returns `None` if zune-jpeg can't decode this image at a
    /// reduced size (lossless JPEG, or a height that's only declared after the first scan), so the
    /// caller decodes at full size instead.
    fn decode_scaled(&mut self, scale: JpegScale) -> Result<Option<DynamicImage>> {
        let (Some((width, height)), Some(len)) = (
            self.decoder.scaled_dimensions(scale),
            self.decoder.scaled_output_buffer_size(scale),
        ) else {
            return Ok(None);
        };
        let mut pixels = vec![0; len];
        self.decoder
            .decode_scaled_into(scale, &mut pixels)
            .map_err(decode_error)?;
        into_image(self.out_color, width as u32, height as u32, pixels).map(Some)
    }
}

fn into_image(color: ColorSpace, width: u32, height: u32, pixels: Vec<u8>) -> Result<DynamicImage> {
    let image: Option<DynamicImage> = match color {
        ColorSpace::RGB => RgbImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::RGBA => RgbaImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::Luma => GrayImage::from_raw(width, height, pixels).map(Into::into),
        ColorSpace::LumaA => GrayAlphaImage::from_raw(width, height, pixels).map(Into::into),
        _ => unreachable!("the output color space is one of the four above"),
    };
    image.ok_or_else(|| Error::Internal("JPEG output has the wrong length".into()))
}

/// The ratio of `scale`, as a float.
fn ratio(scale: JpegScale) -> f64 {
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
fn choose_scale(shrink: f64) -> Option<JpegScale> {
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
                let image = Jpeg::parse(&input, &Limits::default())
                    .unwrap()
                    .decode_scaled(scale)
                    .unwrap()
                    .unwrap();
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
