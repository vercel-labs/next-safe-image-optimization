//! Encoding with the loaded libavif. Without a dynamic loader (wasm), there's never an `Avif`, so
//! only the types are here.

use std::error::Error;
use std::fmt;

use crate::Avif;

/// The channels of each pixel, 8 bits each, with rows tightly packed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
}

impl Layout {
    pub fn channels(self) -> usize {
        match self {
            Layout::Gray => 1,
            Layout::GrayAlpha => 2,
            Layout::Rgb => 3,
            Layout::Rgba => 4,
        }
    }

    #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
    fn has_alpha(self) -> bool {
        matches!(self, Layout::GrayAlpha | Layout::Rgba)
    }
}

/// sRGB pixels.
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    pub pixels: &'a [u8],
}

/// Gray images are always 4:0:0, and lossless ones 4:4:4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subsampling {
    Yuv420,
    Yuv444,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// 0 (worst) to 100 (best). Also used for alpha.
    pub quality: u8,
    /// 0 (fastest) to 9 (slowest), like libvips'. libaom's speed is `9 - effort`.
    pub effort: u8,
    pub subsampling: Subsampling,
    /// Ignores `quality` and `subsampling`, and stores RGB without converting it to YUV (identity
    /// matrix coefficients).
    pub lossless: bool,
    /// How many threads libaom may use, including the calling thread. Above 1, the output can
    /// differ from a single thread's (but not between other counts).
    pub max_threads: u32,
}

#[derive(Debug)]
pub struct EncodeError(String);

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "libavif: {}", self.0)
    }
}

impl Error for EncodeError {}

#[cfg(not(any(unix, windows)))]
impl Avif {
    pub fn encode(&self, _image: &Image, _options: &Options) -> Result<Vec<u8>, EncodeError> {
        unreachable!("libavif can't be loaded on this platform")
    }
}

#[cfg(any(unix, windows))]
mod native {
    use std::ffi::CStr;
    use std::mem::MaybeUninit;
    use std::ptr;

    use nsio_libavif_sys::{self as sys, LibAvif};

    use super::*;

    /// An owned 8-bit `avifImage`, never null.
    struct AvifImage<'a>(*mut sys::avifImage, &'a LibAvif);

    impl<'a> AvifImage<'a> {
        fn try_new(
            lib: &'a LibAvif,
            width: u32,
            height: u32,
            yuv_format: sys::avifPixelFormat,
        ) -> Result<Self, EncodeError> {
            // SAFETY: returns a new image, or null.
            let image = unsafe { lib.avifImageCreate(width, height, 8, yuv_format) };
            // Checked here, since `avifImageDestroy` dereferences null.
            if image.is_null() {
                return Err(EncodeError("out of memory".into()));
            }
            Ok(Self(image, lib))
        }
    }

    impl Drop for AvifImage<'_> {
        fn drop(&mut self) {
            // SAFETY: from `avifImageCreate`, not null, destroyed once.
            unsafe { self.1.avifImageDestroy(self.0) }
        }
    }

    /// An owned `avifEncoder`, never null.
    struct AvifEncoder<'a>(*mut sys::avifEncoder, &'a LibAvif);

    impl<'a> AvifEncoder<'a> {
        fn try_new(lib: &'a LibAvif) -> Result<Self, EncodeError> {
            // SAFETY: returns a new encoder, or null.
            let encoder = unsafe { lib.avifEncoderCreate() };
            // Checked here, since `avifEncoderDestroy` dereferences null.
            if encoder.is_null() {
                return Err(EncodeError("out of memory".into()));
            }
            Ok(Self(encoder, lib))
        }
    }

    impl Drop for AvifEncoder<'_> {
        fn drop(&mut self) {
            // SAFETY: from `avifEncoderCreate`, not null, destroyed once.
            unsafe { self.1.avifEncoderDestroy(self.0) }
        }
    }

    fn result(lib: &LibAvif, what: &str, result: sys::avifResult) -> Result<(), EncodeError> {
        if result == sys::AVIF_RESULT_OK {
            return Ok(());
        }
        // SAFETY: returns a static string for any value.
        let message = unsafe { CStr::from_ptr(lib.avifResultToString(result)) };
        Err(EncodeError(format!(
            "{what}: {}",
            message.to_string_lossy()
        )))
    }

    /// Copies one channel of `image` into a plane with `row_bytes` per row.
    ///
    /// # Safety
    ///
    /// `plane` must have `row_bytes * image.height` writable bytes, and `row_bytes` must be at least
    /// `image.width`.
    unsafe fn copy_channel(image: &Image, channel: usize, plane: *mut u8, row_bytes: u32) {
        let channels = image.layout.channels();
        let width = image.width as usize;
        let rows = image.pixels.chunks_exact(width * channels);
        for (y, row) in rows.enumerate() {
            // SAFETY: the caller guarantees the plane's size.
            let dst =
                unsafe { std::slice::from_raw_parts_mut(plane.add(y * row_bytes as usize), width) };
            for (dst, pixel) in dst.iter_mut().zip(row.chunks_exact(channels)) {
                *dst = pixel[channel];
            }
        }
    }

    impl Avif {
        /// Encodes a still image with libaom, on the calling thread, and up to `max_threads - 1` others.
        pub fn encode(&self, image: &Image, options: &Options) -> Result<Vec<u8>, EncodeError> {
            let invalid = || EncodeError("invalid image dimensions".into());
            let row_bytes: u32 = image
                .width
                .checked_mul(image.layout.channels() as u32)
                .ok_or_else(invalid)?;
            let expected = (row_bytes as usize).checked_mul(image.height as usize);
            if row_bytes == 0 || image.height == 0 || expected != Some(image.pixels.len()) {
                return Err(invalid());
            }
            let lib = &self.lib;
            let gray = matches!(image.layout, Layout::Gray | Layout::GrayAlpha);
            let yuv_format = if gray {
                sys::AVIF_PIXEL_FORMAT_YUV400
            } else if options.lossless || options.subsampling == Subsampling::Yuv444 {
                sys::AVIF_PIXEL_FORMAT_YUV444
            } else {
                sys::AVIF_PIXEL_FORMAT_YUV420
            };

            let avif_image = AvifImage::try_new(lib, image.width, image.height, yuv_format)?;
            // SAFETY: a valid image, whose fields are in every 1.x release.
            unsafe {
                let img = &mut *avif_image.0;
                img.yuvRange = sys::AVIF_RANGE_FULL;
                // Untagged sRGB, like every other output format, as CICP (an `nclx` box).
                img.colorPrimaries = sys::AVIF_COLOR_PRIMARIES_BT709 as u16;
                img.transferCharacteristics = sys::AVIF_TRANSFER_CHARACTERISTICS_SRGB as u16;
                // Gray images only have a Y plane, which is the gray value with any matrix (at full
                // range).
                img.matrixCoefficients = if options.lossless && !gray {
                    sys::AVIF_MATRIX_COEFFICIENTS_IDENTITY as u16
                } else {
                    sys::AVIF_MATRIX_COEFFICIENTS_BT601 as u16
                };
            }

            if gray {
                let planes = if image.layout.has_alpha() {
                    sys::AVIF_PLANES_YUV | sys::AVIF_PLANES_A
                } else {
                    sys::AVIF_PLANES_YUV
                };
                // SAFETY: a valid image.
                result(lib, "allocating planes", unsafe {
                    lib.avifImageAllocatePlanes(avif_image.0, planes)
                })?;
                // SAFETY: the planes were just allocated for this image's size, at 8 bits.
                unsafe {
                    let img = &*avif_image.0;
                    copy_channel(image, 0, img.yuvPlanes[0], img.yuvRowBytes[0]);
                    if image.layout.has_alpha() {
                        copy_channel(image, 1, img.alphaPlane, img.alphaRowBytes);
                    }
                }
            } else {
                let mut rgb = MaybeUninit::<sys::avifRGBImage>::zeroed();
                // SAFETY: zeroed is a valid `avifRGBImage` (integers and a null pointer), and
                // `avifRGBImageSetDefaults` sets it from the image.
                let mut rgb = unsafe {
                    lib.avifRGBImageSetDefaults(rgb.as_mut_ptr(), avif_image.0);
                    rgb.assume_init()
                };
                rgb.format = if image.layout.has_alpha() {
                    sys::AVIF_RGB_FORMAT_RGBA
                } else {
                    sys::AVIF_RGB_FORMAT_RGB
                };
                // Only read: `avifImageRGBToYUV` takes a const `avifRGBImage`.
                rgb.pixels = image.pixels.as_ptr().cast_mut();
                rgb.rowBytes = row_bytes;
                // SAFETY: `pixels` has `rowBytes * height` bytes in the format it describes.
                result(lib, "converting to YUV", unsafe {
                    lib.avifImageRGBToYUV(avif_image.0, &rgb)
                })?;
            }

            let encoder = AvifEncoder::try_new(lib)?;
            let quality = if options.lossless {
                sys::AVIF_QUALITY_LOSSLESS as i32
            } else {
                i32::from(options.quality.min(100))
            };
            // SAFETY: a valid encoder, whose fields are in every 1.x release.
            unsafe {
                let enc = &mut *encoder.0;
                enc.codecChoice = sys::AVIF_CODEC_CHOICE_AOM;
                // libaom starts up to `maxThreads - 1` threads. On Linux, the worker's sandbox
                // enforces that limit (see `crates/worker/src/linux_sandbox/threads.rs`).
                enc.maxThreads = i32::try_from(options.max_threads.max(1)).unwrap_or(i32::MAX);
                enc.speed = 9 - i32::from(options.effort.min(9));
                enc.quality = quality;
                enc.qualityAlpha = quality;
            }

            let mut output = sys::avifRWData {
                data: ptr::null_mut(),
                size: 0,
            };
            // SAFETY: a valid encoder and image, and an empty output.
            let written = unsafe { lib.avifEncoderWrite(encoder.0, avif_image.0, &mut output) };
            if written != sys::AVIF_RESULT_OK {
                // SAFETY: a null-terminated buffer in the encoder, in every 1.x release.
                let detail = unsafe { CStr::from_ptr((*encoder.0).diag.error.as_ptr()) };
                let detail = detail.to_string_lossy();
                // SAFETY: freeing an empty (or partial) output is allowed.
                unsafe { lib.avifRWDataFree(&mut output) };
                let err = result(lib, "encoding", written).unwrap_err();
                return Err(if detail.is_empty() {
                    err
                } else {
                    EncodeError(format!("{} ({detail})", err.0))
                });
            }
            // SAFETY: on success, `data` is null or has `size` bytes. `to_vec` will never panic,
            // so it's always freed.
            let data = unsafe {
                let data = if output.data.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(output.data, output.size).to_vec()
                };
                lib.avifRWDataFree(&mut output);
                data
            };
            Ok(data)
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use crate::status;

    /// Skips (returns `None`) if libavif isn't installed.
    fn avif() -> Option<&'static Avif> {
        match status() {
            Ok(avif) => Some(avif),
            Err(err) => {
                eprintln!("skipping: {err}");
                None
            }
        }
    }

    #[test]
    fn encodes_every_layout() {
        let Some(avif) = avif() else { return };
        for layout in [Layout::Gray, Layout::GrayAlpha, Layout::Rgb, Layout::Rgba] {
            for lossless in [false, true] {
                let (width, height) = (17, 9);
                let pixels: Vec<u8> = (0..width * height * layout.channels() as u32)
                    .map(|i| (i * 7) as u8)
                    .collect();
                let image = Image {
                    width,
                    height,
                    layout,
                    pixels: &pixels,
                };
                let options = Options {
                    quality: 50,
                    effort: 9,
                    subsampling: Subsampling::Yuv420,
                    lossless,
                    max_threads: 1,
                };
                let data = avif.encode(&image, &options).unwrap();
                assert_eq!(&data[4..12], b"ftypavif", "{layout:?}");
            }
        }
    }

    #[test]
    fn rejects_mismatched_buffers() {
        let Some(avif) = avif() else { return };
        let image = Image {
            width: 2,
            height: 2,
            layout: Layout::Rgb,
            pixels: &[0; 11],
        };
        let options = Options {
            quality: 50,
            effort: 4,
            subsampling: Subsampling::Yuv444,
            lossless: false,
            max_threads: 1,
        };
        assert!(avif.encode(&image, &options).is_err());
    }

    /// Without a sandbox, libaom starts its own threads.
    #[test]
    fn encodes_with_threads() {
        let Some(avif) = avif() else { return };
        let (width, height) = (512, 512);
        let pixels: Vec<u8> = (0..width * height * 4).map(|i| (i * 7) as u8).collect();
        let image = Image {
            width,
            height,
            layout: Layout::Rgba,
            pixels: &pixels,
        };
        let encode = |max_threads| {
            let options = Options {
                quality: 50,
                effort: 6,
                subsampling: Subsampling::Yuv420,
                lossless: false,
                max_threads,
            };
            avif.encode(&image, &options).unwrap()
        };
        let two = encode(2);
        assert_eq!(&two[4..12], b"ftypavif");
        assert_eq!(
            encode(4),
            two,
            "the same with any number of threads above 1"
        );
    }
}
