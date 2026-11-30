//! Converts images with embedded ICC profiles to sRGB, like sharp does by default. Output images
//! never carry an ICC profile, so this is required for wide-gamut (e.g. Display P3) inputs to
//! render correctly.
//!
//! `image` only supports CICP color spaces, so this uses moxcms directly. Its default parsing
//! options reject profiles over 10 MB and cap LUT sizes.

use image::DynamicImage;
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

/// Invalid or unsupported profiles are ignored, as browsers do.
pub fn to_srgb(img: DynamicImage, icc: &[u8]) -> DynamicImage {
    let Ok(profile) = ColorProfile::new_from_slice(icc) else {
        return img;
    };
    let layout = match (&img, profile.color_space) {
        (DynamicImage::ImageRgb8(_), DataColorSpace::Rgb) => Layout::Rgb,
        (DynamicImage::ImageRgba8(_), DataColorSpace::Rgb) => Layout::Rgba,
        (DynamicImage::ImageLuma8(_), DataColorSpace::Gray) => Layout::Gray,
        (DynamicImage::ImageLumaA8(_), DataColorSpace::Gray) => Layout::GrayAlpha,
        // e.g. CMYK profiles on JPEGs that were already (naively) converted to RGB.
        _ => return img,
    };
    let srgb = ColorProfile::new_srgb();
    let Ok(transform) =
        profile.create_transform_8bit(layout, &srgb, layout, TransformOptions::default())
    else {
        return img;
    };

    let mut out = vec![0u8; img.as_bytes().len()];
    if transform.transform(img.as_bytes(), &mut out).is_err() {
        return img;
    }
    let (width, height) = (img.width(), img.height());
    match img {
        DynamicImage::ImageRgb8(_) => image::RgbImage::from_raw(width, height, out).map(Into::into),
        DynamicImage::ImageRgba8(_) => {
            image::RgbaImage::from_raw(width, height, out).map(Into::into)
        }
        DynamicImage::ImageLuma8(_) => {
            image::GrayImage::from_raw(width, height, out).map(Into::into)
        }
        DynamicImage::ImageLumaA8(_) => {
            image::GrayAlphaImage::from_raw(width, height, out).map(Into::into)
        }
        _ => None,
    }
    .expect("transform preserves the buffer size")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wraps one A2B0 tag in the ICC header required by `ColorProfile::new_from_slice`.
    fn icc_with_tag(tag: &[u8]) -> Vec<u8> {
        let offset = 144u32;
        let size = offset as usize + tag.len();
        let mut icc = vec![0u8; size];
        icc[0..4].copy_from_slice(&(size as u32).to_be_bytes());
        icc[8..12].copy_from_slice(&0x0430_0000u32.to_be_bytes());
        icc[12..16].copy_from_slice(b"mntr");
        icc[16..20].copy_from_slice(b"RGB ");
        icc[20..24].copy_from_slice(b"XYZ ");
        icc[24..36].copy_from_slice(&[0x07, 0xEA, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0]);
        icc[36..40].copy_from_slice(b"acsp");
        for (offset, value) in [
            (68, 0x0000_F6D6u32),
            (72, 0x0001_0000u32),
            (76, 0x0000_D32Du32),
        ] {
            icc[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        icc[128..132].copy_from_slice(&1u32.to_be_bytes());
        icc[132..136].copy_from_slice(b"A2B0");
        icc[136..140].copy_from_slice(&offset.to_be_bytes());
        icc[140..144].copy_from_slice(&(tag.len() as u32).to_be_bytes());
        icc[offset as usize..].copy_from_slice(tag);
        icc
    }

    fn lut8(in_channels: u8, out_channels: u8, grid_points: u8) -> Vec<u8> {
        let clut_size = (grid_points as usize).pow(in_channels.into()) * out_channels as usize;
        let mut tag =
            vec![0u8; 48 + 256 * in_channels as usize + clut_size + 256 * out_channels as usize];
        tag[0..4].copy_from_slice(b"mft1");
        tag[8] = in_channels;
        tag[9] = out_channels;
        tag[10] = grid_points;
        for i in 0..3 {
            let offset = 12 + i * 16;
            tag[offset..offset + 4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        }
        tag
    }

    fn mab_with_degenerate_grid() -> Vec<u8> {
        let mut tag = vec![0u8; 48 + 20 + 3];
        tag[0..4].copy_from_slice(b"mAB ");
        tag[8] = 3;
        tag[9] = 3;
        tag[24..28].copy_from_slice(&48u32.to_be_bytes());
        tag[48..51].fill(1);
        tag[64] = 1;
        tag
    }

    #[test]
    fn rejects_malformed_icc_cluts() {
        // These reached unchecked interpolation indices in moxcms 0.8.1. A crafted embedded ICC
        // profile could therefore cause an out-of-bounds read during otherwise safe image processing.
        for tag in [
            lut8(3, 3, 1),
            mab_with_degenerate_grid(),
            lut8(4, 4, 2), // Neither side is the three-channel PCS.
        ] {
            assert!(ColorProfile::new_from_slice(&icc_with_tag(&tag)).is_err());
        }
    }
}
