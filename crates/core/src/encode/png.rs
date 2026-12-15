use std::borrow::Cow;

use image::DynamicImage;
use nsio_libimagequant::{Attributes, Image};
use png::{BitDepth, ColorType, DeflateCompression, Encoder, Filter};

use crate::error::{Error, Result};

#[derive(Clone, Debug)]
pub struct PngSpec {
    /// zlib compression level, 0-9.
    pub compression_level: u8,
    /// `None` picks per output: on for truecolor, which almost always benefits from filtering, and
    /// off for palettes, like sharp (whose default is off for both).
    pub adaptive_filtering: Option<bool>,
    /// Quantizes to a palette of at most 256 colors with libimagequant, like sharp, which does it
    /// whenever `quality` or `effort` is set. `None` writes truecolor.
    pub palette: Option<PaletteSpec>,
}

impl Default for PngSpec {
    fn default() -> Self {
        Self {
            compression_level: 6,
            adaptive_filtering: None,
            palette: None,
        }
    }
}

/// The defaults are sharp's.
#[derive(Clone, Debug)]
pub struct PaletteSpec {
    /// 0-100: the fewest colors that reach this quality.
    pub quality: u8,
    /// 1 (fastest) to 10 (slowest). libimagequant's speed is `11 - effort`, like libvips.
    pub effort: u8,
}

impl Default for PaletteSpec {
    fn default() -> Self {
        Self {
            quality: 100,
            effort: 7,
        }
    }
}

/// sharp's default `dither`, which isn't an option.
const DITHERING_LEVEL: f32 = 1.0;

fn map_err(err: impl std::fmt::Display) -> Error {
    Error::Encode(err.to_string())
}

/// An 8-bit palette image: RGB palette entries, alpha for each entry up to the last one that isn't
/// opaque (PNG's `tRNS`, empty if every entry is opaque), and one index per pixel.
struct Quantized {
    palette: Vec<u8>,
    trns: Vec<u8>,
    indexes: Vec<u8>,
}

/// Like libvips's `vips__quantise_image`: converts to RGBA, and quantizes with a minimum quality of
/// 0, so it never fails for quality.
fn quantize(img: &DynamicImage, spec: &PaletteSpec) -> Result<Quantized> {
    let rgba = match img.as_rgba8() {
        Some(rgba) => Cow::Borrowed(rgba.as_raw()),
        None => Cow::Owned(img.to_rgba8().into_raw()),
    };
    let quantize_err = |err| Error::Encode(format!("PNG quantization failed: {err}"));

    let mut attr = Attributes::new();
    attr.set_quality(0, spec.quality.into())
        .map_err(quantize_err)?;
    attr.set_speed(11 - u32::from(spec.effort.clamp(1, 10)))
        .map_err(quantize_err)?;
    let mut image = Image::from_bytes(
        &attr,
        &rgba,
        img.width() as usize,
        img.height() as usize,
        0.0,
    )
    .map_err(quantize_err)?;
    let mut result = attr.quantize(&mut image).map_err(quantize_err)?;
    result
        .set_dithering_level(DITHERING_LEVEL)
        .map_err(quantize_err)?;
    let (colors, indexes) = result.remap(&mut image).map_err(quantize_err)?;

    let palette = colors.iter().flat_map(|c| [c.r, c.g, c.b]).collect();
    let opaque_tail = colors.iter().rev().take_while(|c| c.a == 255).count();
    let trns = colors[..colors.len() - opaque_tail]
        .iter()
        .map(|c| c.a)
        .collect();
    Ok(Quantized {
        palette,
        trns,
        indexes,
    })
}

pub fn encode(img: &DynamicImage, spec: &PngSpec) -> Result<(Vec<u8>, u8)> {
    let (color_type, channels) = match img {
        DynamicImage::ImageLuma8(_) => (ColorType::Grayscale, 1),
        DynamicImage::ImageLumaA8(_) => (ColorType::GrayscaleAlpha, 2),
        DynamicImage::ImageRgb8(_) => (ColorType::Rgb, 3),
        _ => (ColorType::Rgba, 4),
    };
    let quantized = spec
        .palette
        .as_ref()
        .map(|p| quantize(img, p))
        .transpose()?;

    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, img.width(), img.height());
    encoder.set_depth(BitDepth::Eight);
    encoder.set_deflate_compression(match spec.compression_level {
        0 => DeflateCompression::NoCompression,
        level => DeflateCompression::Level(level),
    });
    encoder.set_filter(if spec.adaptive_filtering.unwrap_or(quantized.is_none()) {
        Filter::Adaptive
    } else {
        Filter::NoFilter
    });
    let data = match &quantized {
        Some(q) => {
            encoder.set_color(ColorType::Indexed);
            encoder.set_palette(q.palette.as_slice());
            if !q.trns.is_empty() {
                encoder.set_trns(q.trns.as_slice());
            }
            q.indexes.as_slice()
        }
        None => {
            encoder.set_color(color_type);
            img.as_bytes()
        }
    };

    let mut writer = encoder.write_header().map_err(map_err)?;
    {
        let mut stream = writer.stream_writer().map_err(map_err)?;
        std::io::Write::write_all(&mut stream, data).map_err(map_err)?;
        stream.finish().map_err(map_err)?;
    }
    writer.finish().map_err(map_err)?;
    // Like sharp, the channels of the image that was encoded, even if it was quantized.
    Ok((out, channels))
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    fn gradient() -> DynamicImage {
        RgbaImage::from_fn(64, 48, |x, y| {
            Rgba([
                (x * 4) as u8,
                (y * 5) as u8,
                128,
                if x < 8 { 0 } else { 255 },
            ])
        })
        .into()
    }

    #[test]
    fn quality_below_100_writes_a_palette() {
        let img = gradient();
        let spec = PngSpec {
            palette: Some(PaletteSpec {
                quality: 50,
                ..PaletteSpec::default()
            }),
            ..PngSpec::default()
        };
        let (data, channels) = encode(&img, &spec).unwrap();
        assert_eq!(channels, 4);

        let decoder = png::Decoder::new(std::io::Cursor::new(&data));
        let reader = decoder.read_info().unwrap();
        let info = reader.info();
        assert_eq!(info.color_type, ColorType::Indexed);
        let palette = info.palette.as_ref().unwrap();
        assert!(palette.len() % 3 == 0 && palette.len() / 3 <= 256);
        // The transparent column needs a transparent entry, and only entries up to the last
        // non-opaque one are written.
        let trns = info.trns.as_ref().unwrap();
        assert!(trns.contains(&0));
        assert_ne!(trns.last(), Some(&255));

        // The decoded image is close to the original.
        let decoded = image::load_from_memory(&data).unwrap().into_rgba8();
        let original = img.into_rgba8();
        for (a, b) in decoded.pixels().zip(original.pixels()) {
            assert_eq!(a[3], b[3]);
            if b[3] == 255 {
                for c in 0..3 {
                    assert!(a[c].abs_diff(b[c]) <= 32, "{a:?} vs {b:?}");
                }
            }
        }
    }

    #[test]
    fn truecolor_by_default() {
        let img = gradient();
        let (data, _) = encode(&img, &PngSpec::default()).unwrap();
        let decoded = image::load_from_memory(&data).unwrap();
        assert_eq!(decoded.color(), image::ColorType::Rgba8);
        assert_eq!(decoded.into_rgba8(), img.into_rgba8());
    }
}
