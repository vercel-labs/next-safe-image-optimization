//! Pixel operations. Images are always one of `ImageLuma8`, `ImageLumaA8`, `ImageRgb8`, or
//! `ImageRgba8` (see [`crate::decode::normalize`]).

use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};

use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::orientation::Transform;

/// The filters that `image` implements, named like sharp's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kernel {
    Nearest,
    Linear,
    Cubic,
    Lanczos3,
}

/// Like sharp's `fit: 'cover'` (its default): the aspect ratio is kept, and if both dimensions are
/// given, the excess is cropped, centered.
#[derive(Clone, Debug)]
pub struct ResizeSpec {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub kernel: Kernel,
    pub without_enlargement: bool,
    pub without_reduction: bool,
}

pub fn channels(img: &DynamicImage) -> u8 {
    img.color().channel_count()
}

/// Port of sharp's `ResolveShrink`, for `fit: 'cover'`. Returns `(horizontal, vertical)` shrink
/// factors, where values greater than one reduce the image.
fn resolve_shrink(
    (width, height): (u32, u32),
    (target_width, target_height): (Option<u32>, Option<u32>),
    without_enlargement: bool,
    without_reduction: bool,
) -> (f64, f64) {
    let (width, height) = (f64::from(width), f64::from(height));
    let mut shrink = match (target_width, target_height) {
        // The cropped axis shrinks less.
        (Some(tw), Some(th)) => (width / f64::from(tw)).min(height / f64::from(th)),
        (Some(tw), None) => width / f64::from(tw),
        (None, Some(th)) => height / f64::from(th),
        (None, None) => 1.0,
    };
    if without_reduction {
        shrink = shrink.min(1.0);
    } else if without_enlargement {
        shrink = shrink.max(1.0);
    }
    // Don't shrink an axis to zero.
    (shrink.min(width), shrink.min(height))
}

/// How much an image of this size will shrink on its least-shrunk axis (sharp's `ResolveShrink`, as
/// a single factor: greater than one reduces it, less than one enlarges it, and 1 if it isn't
/// resized). Decoders that can produce a scaled image directly use this to do part of the resize
/// while decoding, so that [`resize`] only has the rest left to do (if anything): vector images
/// (SVG) are rendered at `1 / shrink`, like sharp, and JPEGs are decoded with a reduced IDCT (see
/// `decode/jpeg.rs`).
pub fn load_shrink((width, height): (u32, u32), spec: &ResizeSpec, transform: Transform) -> f64 {
    let targets = transform.input_dims((spec.width, spec.height));
    if targets == (None, None) {
        return 1.0;
    }
    let (hshrink, vshrink) = resolve_shrink(
        (width, height),
        targets,
        spec.without_enlargement,
        spec.without_reduction,
    );
    hshrink.min(vshrink)
}

fn scaled_dim(dim: u32, shrink: f64) -> f64 {
    (f64::from(dim) / shrink).round().max(1.0)
}

/// The output size on one axis, and how many input pixels it covers (all of them, unless it's
/// cropped to `target`).
fn crop_dim(dim: u32, target: Option<u32>, shrink: f64) -> (f64, u32) {
    let resized = scaled_dim(dim, shrink);
    match target {
        Some(target) if f64::from(target) < resized => {
            let cropped = (f64::from(target) * shrink).round() as u32;
            (f64::from(target), cropped.clamp(1, dim))
        }
        _ => (resized, dim),
    }
}

/// Metadata for a JPEG decoded with a reduced IDCT (see `decode/jpeg.rs`): the decoded image has
/// dimensions `ceil(width * ratio)` by `ceil(height * ratio)`, and [`resize`] computes the output
/// size and crop from the full dimensions before mapping the crop onto the reduced pixels.
#[derive(Clone, Copy, Debug)]
pub struct Reduced {
    /// Full (unreduced) coded width of the input.
    pub width: u32,
    /// Full (unreduced) coded height of the input.
    pub height: u32,
    /// Exact reduced-IDCT scale ratio (`1/2`, `1/4`, or `1/8`).
    pub ratio: f64,
}

/// Resizes in the input frame, where `transform` is the rotation that will be applied afterwards.
/// The crop is centered, so it's the same in either frame.
///
/// With `reduced`, the output size and crop are computed from the full size, exactly as if the
/// image had been decoded at full size (so the output's dimensions don't depend on the reduced
/// size's rounding), and the crop is then mapped onto the reduced pixels.
pub fn resize(
    img: DynamicImage,
    reduced: Option<Reduced>,
    spec: &ResizeSpec,
    transform: Transform,
    limits: &Limits,
) -> Result<DynamicImage> {
    let (width, height) = reduced.map_or((img.width(), img.height()), |r| (r.width, r.height));
    let (target_width, target_height) = transform.input_dims((spec.width, spec.height));
    if reduced.is_none() && target_width.is_none() && target_height.is_none() {
        return Ok(img);
    }
    let (hshrink, vshrink) = resolve_shrink(
        (width, height),
        (target_width, target_height),
        spec.without_enlargement,
        spec.without_reduction,
    );
    // Crop before resizing, so that we don't resample pixels we're going to throw away.
    let (out_width, crop_width) = crop_dim(width, target_width, hshrink);
    let (out_height, crop_height) = crop_dim(height, target_height, vshrink);
    // Check before casting, in case of overflow.
    limits.check_output(out_width, out_height, channels(&img))?;
    let (out_width, out_height) = (out_width as u32, out_height as u32);
    let crop = (
        (width - crop_width) / 2,
        (height - crop_height) / 2,
        crop_width,
        crop_height,
    );
    let ratio = match reduced {
        Some(reduced) => reduced.ratio,
        None if crop == (0, 0, width, height) && (out_width, out_height) == (width, height) => {
            return Ok(img);
        }
        None => 1.0,
    };
    // The reduced image covers at least `ratio` of the full size on each axis (it's rounded up),
    // so the scaled crop is always inside it.
    let crop = (
        f64::from(crop.0) * ratio,
        f64::from(crop.1) * ratio,
        f64::from(crop.2) * ratio,
        f64::from(crop.3) * ratio,
    );
    // The memory limit bounds fast_image_resize's buffers (the worker exits if they exceed it).
    resample(img, crop, out_width, out_height, spec.kernel)
}

/// `fast_image_resize` uses SIMD and premultiplies alpha internally, so transparent pixels don't
/// bleed color into their neighbors.
fn resample(
    img: DynamicImage,
    crop: (f64, f64, f64, f64),
    width: u32,
    height: u32,
    kernel: Kernel,
) -> Result<DynamicImage> {
    let (x, y, crop_width, crop_height) = crop;
    let mut out: DynamicImage = match &img {
        DynamicImage::ImageLuma8(_) => GrayImage::new(width, height).into(),
        DynamicImage::ImageLumaA8(_) => GrayAlphaImage::new(width, height).into(),
        DynamicImage::ImageRgb8(_) => RgbImage::new(width, height).into(),
        DynamicImage::ImageRgba8(_) => RgbaImage::new(width, height).into(),
        _ => unreachable!("images are normalized to 8 bits per channel after decoding"),
    };
    let filter = match kernel {
        Kernel::Nearest => ResizeAlg::Nearest,
        Kernel::Linear => ResizeAlg::Convolution(FilterType::Bilinear),
        Kernel::Cubic => ResizeAlg::Convolution(FilterType::CatmullRom),
        Kernel::Lanczos3 => ResizeAlg::Convolution(FilterType::Lanczos3),
    };
    let options = ResizeOptions::new()
        .crop(x, y, crop_width, crop_height)
        .resize_alg(filter)
        .use_alpha(true);
    Resizer::new()
        .resize(&img, &mut out, &options)
        .map_err(|err| Error::Internal(format!("failed to resize image: {err}")))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use image::{GrayAlphaImage, GrayImage};

    use super::*;

    #[test]
    fn shrink() {
        let r = |w, h, tw, th| resolve_shrink((w, h), (tw, th), false, false);
        assert_eq!(r(1000, 500, Some(100), Some(100)), (5.0, 5.0));
        assert_eq!(r(1000, 500, Some(100), None), (10.0, 10.0));
        assert_eq!(r(1000, 500, None, Some(100)), (5.0, 5.0));
        assert_eq!(
            resolve_shrink((10, 10), (Some(20), Some(20)), true, false),
            (1.0, 1.0)
        );
        assert_eq!(
            resolve_shrink((10, 10), (Some(5), None), false, true),
            (1.0, 1.0)
        );
    }

    fn spec(width: u32, height: u32) -> ResizeSpec {
        ResizeSpec {
            width: Some(width),
            height: Some(height),
            kernel: Kernel::Nearest,
            without_enlargement: false,
            without_reduction: false,
        }
    }

    #[test]
    fn cover_crops_centered() {
        let img: DynamicImage = GrayImage::from_fn(4, 2, |x, _| image::Luma([x as u8])).into();
        let out = resize(
            img,
            None,
            &spec(2, 2),
            Transform::IDENTITY,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(out.as_bytes(), &[1, 2, 1, 2]);
    }

    #[test]
    fn reduced_uses_the_full_size() {
        // A 1001x667 image at 1/8 is 126x84 (rounded up), whose aspect ratio is a little different.
        // The output and crop are the full size's, mapped onto the reduced pixels.
        let img: DynamicImage = GrayImage::from_fn(126, 84, |x, _| image::Luma([x as u8])).into();
        let reduced = Reduced {
            width: 1001,
            height: 667,
            ratio: 0.125,
        };
        let mut spec = spec(100, 100);
        spec.kernel = Kernel::Linear;
        let out = resize(
            img,
            Some(reduced),
            &spec,
            Transform::IDENTITY,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!((out.width(), out.height()), (100, 100));
        // The centered 667x667 crop starts at x = 167 (20.875 at 1/8), so the first output column
        // averages reduced columns around 21.
        let first = out.as_bytes()[0];
        assert!((20..=22).contains(&first), "{first}");

        // Without a crop, it's the same size a full-size decode would resize to.
        let img: DynamicImage = GrayImage::new(126, 84).into();
        spec.height = None;
        spec.width = Some(37);
        let out = resize(
            img,
            Some(reduced),
            &spec,
            Transform::IDENTITY,
            &Limits::default(),
        )
        .unwrap();
        // 667 / (1001 / 37) = 24.65.
        assert_eq!((out.width(), out.height()), (37, 25));
    }

    #[test]
    fn premultiplies_alpha() {
        // A transparent white pixel next to an opaque black one.
        let img: DynamicImage = GrayAlphaImage::from_fn(2, 1, |x, _| {
            image::LumaA([255 - x as u8 * 255, x as u8 * 255])
        })
        .into();
        let mut spec = spec(1, 1);
        spec.height = None;
        spec.kernel = Kernel::Linear;
        let out = resize(img, None, &spec, Transform::IDENTITY, &Limits::default()).unwrap();
        // Half transparent, and still black.
        assert_eq!(out.as_bytes(), &[0, 128]);
    }
}
