//! High-level bindings to the BSD-2-Clause licensed fork of libimagequant 2.4.1
//! maintained at <https://github.com/lovell/libimagequant>.
//!
//! libimagequant converts RGBA images to 8-bit palettes with alpha.
//!
//! ```
//! # use nsio_alloc as _; // defines the allocator that libimagequant is compiled to use
//! use nsio_libimagequant::{Attributes, Image, Rgba};
//!
//! let (width, height) = (64, 64);
//! let pixels: Vec<Rgba> = (0..width * height)
//!     .map(|i| Rgba::new((i % width * 4) as u8, (i / width * 4) as u8, 128, 255))
//!     .collect();
//!
//! let mut attr = Attributes::new();
//! attr.set_max_colors(16)?;
//!
//! let mut image = Image::new(&attr, &pixels, width, height, 0.0)?;
//! let mut result = attr.quantize(&mut image)?;
//! let (palette, indexes) = result.remap(&mut image)?;
//!
//! assert!(palette.len() <= 16);
//! assert_eq!(indexes.len(), width * height);
//! # Ok::<(), nsio_libimagequant::Error>(())
//! ```

use std::ffi::{CStr, c_char, c_int, c_void};
use std::fmt;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::Arc;

use nsio_libimagequant_sys as sys;

/// Version of the underlying C library, e.g. `20401` for 2.4.1.
pub const VERSION: u32 = sys::LIQ_VERSION;

/// An error reported by libimagequant or by argument validation in this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Error {
    /// The image could not be quantized to at least the minimum quality set
    /// with [`Attributes::set_quality`].
    QualityTooLow,
    /// An argument was outside of its allowed range.
    ValueOutOfRange,
    OutOfMemory,
    NotReady,
    BitmapNotAvailable,
    /// The output buffer is smaller than `width * height` bytes.
    BufferTooSmall,
    InvalidPointer,
    /// The pixel buffer length does not match the image dimensions.
    SizeMismatch,
    /// An error code this crate does not know about.
    Unknown(u32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::QualityTooLow => f.write_str("quality too low"),
            Error::ValueOutOfRange => f.write_str("value out of range"),
            Error::OutOfMemory => f.write_str("out of memory"),
            Error::NotReady => f.write_str("not ready"),
            Error::BitmapNotAvailable => f.write_str("bitmap not available"),
            Error::BufferTooSmall => f.write_str("buffer too small"),
            Error::InvalidPointer => f.write_str("invalid pointer"),
            Error::SizeMismatch => {
                f.write_str("pixel buffer length does not match image dimensions")
            }
            Error::Unknown(code) => write!(f, "unknown libimagequant error {code}"),
        }
    }
}

impl std::error::Error for Error {}

fn check(code: sys::liq_error::Type) -> Result<(), Error> {
    use sys::liq_error::*;
    Err(match code {
        LIQ_OK => return Ok(()),
        LIQ_QUALITY_TOO_LOW => Error::QualityTooLow,
        LIQ_VALUE_OUT_OF_RANGE => Error::ValueOutOfRange,
        LIQ_OUT_OF_MEMORY => Error::OutOfMemory,
        LIQ_NOT_READY => Error::NotReady,
        LIQ_BITMAP_NOT_AVAILABLE => Error::BitmapNotAvailable,
        LIQ_BUFFER_TOO_SMALL => Error::BufferTooSmall,
        LIQ_INVALID_POINTER => Error::InvalidPointer,
        // The enum's underlying type is signed on MSVC.
        #[allow(clippy::unnecessary_cast)]
        other => Error::Unknown(other as u32),
    })
}

fn to_c_int(value: u32) -> Result<c_int, Error> {
    c_int::try_from(value).map_err(|_| Error::ValueOutOfRange)
}

/// An 8-bit RGBA color with non-premultiplied alpha.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

// `&[Rgba]` is handed to C as an RGBA byte buffer and `liq_color` arrays are
// read back as `&[Rgba]`.
const _: () = {
    assert!(size_of::<Rgba>() == 4 && align_of::<Rgba>() == 1);
    assert!(size_of::<sys::liq_color>() == 4 && align_of::<sys::liq_color>() == 1);
};

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

impl From<[u8; 4]> for Rgba {
    fn from([r, g, b, a]: [u8; 4]) -> Self {
        Self { r, g, b, a }
    }
}

impl From<Rgba> for [u8; 4] {
    fn from(c: Rgba) -> Self {
        [c.r, c.g, c.b, c.a]
    }
}

type LogCallback = Box<dyn Fn(&str) + Send + Sync>;

unsafe extern "C" fn log_trampoline(
    _attr: *const sys::liq_attr,
    message: *const c_char,
    user_info: *mut c_void,
) {
    // SAFETY: `user_info` is the `LogCallback` kept alive by the `Attributes`
    // that registered this function, and `message` is a NUL-terminated string.
    let (callback, message) =
        unsafe { (&*user_info.cast::<LogCallback>(), CStr::from_ptr(message)) };
    callback(&message.to_string_lossy());
}

/// Quantization settings.
pub struct Attributes {
    ptr: NonNull<sys::liq_attr>,
    // Shared with clones, because `liq_attr_copy` copies the callback pointer.
    log_callback: Option<Arc<LogCallback>>,
}

// SAFETY: `liq_attr` is plain data with no thread affinity, the C library only
// reads it through `*const` pointers, and the log callback is `Send + Sync`.
unsafe impl Send for Attributes {}
unsafe impl Sync for Attributes {}

impl Attributes {
    /// Creates settings with the library defaults: 256 colors, speed 5, and
    /// no quality limits.
    ///
    /// # Panics
    ///
    /// Panics if memory allocation fails.
    pub fn new() -> Self {
        // SAFETY: no preconditions.
        let ptr = unsafe { sys::liq_attr_create() };
        Self {
            ptr: NonNull::new(ptr).expect("liq_attr_create failed"),
            log_callback: None,
        }
    }

    /// Sets the maximum number of palette colors, from 2 to 256.
    pub fn set_max_colors(&mut self, colors: u32) -> Result<(), Error> {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        check(unsafe { sys::liq_set_max_colors(self.ptr.as_ptr(), to_c_int(colors)?) })
    }

    pub fn max_colors(&self) -> u32 {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_get_max_colors(self.ptr.as_ptr()) as u32 }
    }

    /// Sets the speed/quality trade-off, from 1 (slowest, best quality) to 10
    /// (fastest).
    pub fn set_speed(&mut self, speed: u32) -> Result<(), Error> {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        check(unsafe { sys::liq_set_speed(self.ptr.as_ptr(), to_c_int(speed)?) })
    }

    pub fn speed(&self) -> u32 {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_get_speed(self.ptr.as_ptr()) as u32 }
    }

    /// Sets the quality range, each from 0 to 100, with `minimum <= target`.
    ///
    /// Quantization uses the fewest colors that reach `target`, and fails with
    /// [`Error::QualityTooLow`] if `minimum` cannot be reached.
    pub fn set_quality(&mut self, minimum: u32, target: u32) -> Result<(), Error> {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        check(unsafe {
            sys::liq_set_quality(self.ptr.as_ptr(), to_c_int(minimum)?, to_c_int(target)?)
        })
    }

    pub fn min_quality(&self) -> u32 {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_get_min_quality(self.ptr.as_ptr()) as u32 }
    }

    pub fn max_quality(&self) -> u32 {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_get_max_quality(self.ptr.as_ptr()) as u32 }
    }

    /// Alpha values at or above this are made fully opaque. Only affects
    /// images created after this call. 255 (the default) disables this.
    pub fn set_min_opacity(&mut self, min: u8) {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        let res = unsafe { sys::liq_set_min_opacity(self.ptr.as_ptr(), min.into()) };
        debug_assert_eq!(res, sys::liq_error::LIQ_OK);
    }

    pub fn min_opacity(&self) -> u8 {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_get_min_opacity(self.ptr.as_ptr()) as u8 }
    }

    /// Ignores this many least significant bits of each channel, from 0 to 4.
    pub fn set_min_posterization(&mut self, bits: u32) -> Result<(), Error> {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        check(unsafe { sys::liq_set_min_posterization(self.ptr.as_ptr(), to_c_int(bits)?) })
    }

    pub fn min_posterization(&self) -> u32 {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_get_min_posterization(self.ptr.as_ptr()) as u32 }
    }

    /// Puts the fully transparent color, if any, at the end of the palette
    /// instead of the start.
    pub fn set_last_index_transparent(&mut self, is_last: bool) {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_set_last_index_transparent(self.ptr.as_ptr(), is_last.into()) }
    }

    /// Registers a callback that receives the library's diagnostic messages.
    ///
    /// Clones of these attributes share the callback. A panic in the callback
    /// aborts the process.
    pub fn set_log_callback(&mut self, callback: impl Fn(&str) + Send + Sync + 'static) {
        let callback: Arc<LogCallback> = Arc::new(Box::new(callback));
        // SAFETY: `self.ptr` is a live `liq_attr`. The user pointer stays
        // valid for as long as C can call it because `self` (and any clone)
        // holds the `Arc`.
        unsafe {
            sys::liq_set_log_callback(
                self.ptr.as_ptr(),
                Some(log_trampoline),
                Arc::as_ptr(&callback) as *mut c_void,
            );
        }
        self.log_callback = Some(callback);
    }

    pub fn clear_log_callback(&mut self) {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        unsafe { sys::liq_set_log_callback(self.ptr.as_ptr(), None, std::ptr::null_mut()) };
        self.log_callback = None;
    }

    /// Generates a palette for `image`.
    pub fn quantize(&self, image: &mut Image<'_>) -> Result<QuantizationResult, Error> {
        // `liq_image_quantize` never reports failure, so use the older
        // NULL-returning function.
        // SAFETY: both pointers are live handles, `image` is exclusively
        // borrowed, and the attributes are only read.
        let ptr = unsafe { sys::liq_quantize_image(self.ptr.as_ptr(), image.ptr.as_ptr()) };
        match NonNull::new(ptr) {
            Some(ptr) => Ok(QuantizationResult { ptr }),
            // The C API doesn't say why it failed, but without a minimum
            // quality the only possible cause is a failed allocation.
            None if self.min_quality() > 0 => Err(Error::QualityTooLow),
            None => Err(Error::OutOfMemory),
        }
    }
}

impl Default for Attributes {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for Attributes {
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` is a live `liq_attr`.
        let ptr = unsafe { sys::liq_attr_copy(self.ptr.as_ptr()) };
        Self {
            ptr: NonNull::new(ptr).expect("liq_attr_copy failed"),
            log_callback: self.log_callback.clone(),
        }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is a live `liq_attr` that is not used again.
        unsafe { sys::liq_attr_destroy(self.ptr.as_ptr()) }
    }
}

impl fmt::Debug for Attributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attributes")
            .field("max_colors", &self.max_colors())
            .field("speed", &self.speed())
            .field("min_quality", &self.min_quality())
            .field("max_quality", &self.max_quality())
            .field("min_opacity", &self.min_opacity())
            .field("min_posterization", &self.min_posterization())
            .finish_non_exhaustive()
    }
}

/// An RGBA image to be quantized and/or remapped.
///
/// The `'pixels` lifetime is that of the borrowed pixel buffer, or `'static`
/// if the image owns its pixels.
pub struct Image<'pixels> {
    ptr: NonNull<sys::liq_image>,
    // Set by `new_owned`; a `Box<[Rgba]>` turned into a raw pointer because C
    // keeps pointers into it.
    owned_pixels: Option<NonNull<[Rgba]>>,
    _pixels: PhantomData<&'pixels [Rgba]>,
}

// SAFETY: `liq_image` has no thread affinity, the pixels it points to are
// `Sync`, and it is only mutated through `&mut self`.
unsafe impl Send for Image<'_> {}
unsafe impl Sync for Image<'_> {}

impl<'pixels> Image<'pixels> {
    /// Creates an image that borrows `pixels`, which must hold exactly
    /// `width * height` pixels in row-major order.
    ///
    /// `gamma` is the gamma of the pixel data, in the range `0.0..=1.0`.
    /// `0.0` selects the default of 1/2.2 (sRGB).
    pub fn new(
        attr: &Attributes,
        pixels: &'pixels [Rgba],
        width: usize,
        height: usize,
        gamma: f64,
    ) -> Result<Self, Error> {
        if width.checked_mul(height) != Some(pixels.len()) {
            return Err(Error::SizeMismatch);
        }
        let c_width = c_int::try_from(width).map_err(|_| Error::ValueOutOfRange)?;
        let c_height = c_int::try_from(height).map_err(|_| Error::ValueOutOfRange)?;
        // Validated here because `liq_image_create_rgba` dereferences NULL
        // when it rejects the gamma, and lets NaN through.
        if c_width == 0
            || c_height == 0
            || c_int::try_from(pixels.len()).is_err()
            || !(0.0..=1.0).contains(&gamma)
        {
            return Err(Error::ValueOutOfRange);
        }

        // SAFETY: `attr.ptr` is a live `liq_attr`. `pixels` holds
        // `width * height` RGBA pixels that outlive the returned image, and
        // although the parameter is `void*`, the library never writes to it.
        let ptr = unsafe {
            sys::liq_image_create_rgba(
                attr.ptr.as_ptr(),
                pixels.as_ptr() as *mut c_void,
                c_width,
                c_height,
                gamma,
            )
        };
        Ok(Self {
            ptr: NonNull::new(ptr).ok_or(Error::OutOfMemory)?,
            owned_pixels: None,
            _pixels: PhantomData,
        })
    }

    /// Like [`Image::new`], but takes `width * height * 4` bytes of RGBA data.
    pub fn from_bytes(
        attr: &Attributes,
        bytes: &'pixels [u8],
        width: usize,
        height: usize,
        gamma: f64,
    ) -> Result<Self, Error> {
        if !bytes.len().is_multiple_of(4) {
            return Err(Error::SizeMismatch);
        }
        // SAFETY: `Rgba` is four `u8`s with alignment 1, so this is the same
        // memory viewed with a different element size.
        let pixels: &'pixels [Rgba] =
            unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast(), bytes.len() / 4) };
        Self::new(attr, pixels, width, height, gamma)
    }
}

impl Image<'static> {
    /// Like [`Image::new`], but takes ownership of the pixels.
    pub fn new_owned(
        attr: &Attributes,
        pixels: impl Into<Box<[Rgba]>>,
        width: usize,
        height: usize,
        gamma: f64,
    ) -> Result<Self, Error> {
        let raw = Box::into_raw(pixels.into());
        // SAFETY: `raw` came from `Box::into_raw` and is freed either right
        // here on failure or in `Drop`, after the `liq_image` using it.
        match Image::new(attr, unsafe { &*raw }, width, height, gamma) {
            Ok(mut image) => {
                image.owned_pixels = NonNull::new(raw);
                Ok(image)
            }
            Err(err) => {
                drop(unsafe { Box::from_raw(raw) });
                Err(err)
            }
        }
    }
}

impl Image<'_> {
    pub fn width(&self) -> usize {
        // SAFETY: `self.ptr` is a live `liq_image`.
        unsafe { sys::liq_image_get_width(self.ptr.as_ptr()) as usize }
    }

    pub fn height(&self) -> usize {
        // SAFETY: `self.ptr` is a live `liq_image`.
        unsafe { sys::liq_image_get_height(self.ptr.as_ptr()) as usize }
    }

    /// Reserves a palette entry for exactly this color. Up to 256 colors can
    /// be added, and they count towards [`Attributes::set_max_colors`].
    pub fn add_fixed_color(&mut self, color: Rgba) -> Result<(), Error> {
        let Rgba { r, g, b, a } = color;
        // SAFETY: `self.ptr` is a live `liq_image`.
        check(unsafe {
            sys::liq_image_add_fixed_color(self.ptr.as_ptr(), sys::liq_color { r, g, b, a })
        })
    }
}

impl Drop for Image<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is a live `liq_image` that is not used again, and
        // nothing refers to the owned pixels once it is destroyed.
        unsafe {
            sys::liq_image_destroy(self.ptr.as_ptr());
            if let Some(pixels) = self.owned_pixels {
                drop(Box::from_raw(pixels.as_ptr()));
            }
        }
    }
}

impl fmt::Debug for Image<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.width())
            .field("height", &self.height())
            .finish_non_exhaustive()
    }
}

/// A palette generated by [`Attributes::quantize`].
pub struct QuantizationResult {
    ptr: NonNull<sys::liq_result>,
}

// SAFETY: `liq_result` has no thread affinity and is only mutated through
// `&mut self`.
unsafe impl Send for QuantizationResult {}
unsafe impl Sync for QuantizationResult {}

impl QuantizationResult {
    /// Sets the amount of dithering used by remapping, from 0.0 (none) to 1.0
    /// (full).
    pub fn set_dithering_level(&mut self, level: f32) -> Result<(), Error> {
        // The C function validates the previous level instead of the new one.
        if !(0.0..=1.0).contains(&level) {
            return Err(Error::ValueOutOfRange);
        }
        // SAFETY: `self.ptr` is a live `liq_result`.
        check(unsafe { sys::liq_set_dithering_level(self.ptr.as_ptr(), level) })
    }

    /// Sets the gamma of the remapped output, which must be between 0.0 and
    /// 1.0, exclusive. Defaults to the gamma of the quantized image.
    pub fn set_output_gamma(&mut self, gamma: f64) -> Result<(), Error> {
        // The C range check lets NaN through.
        if gamma.is_nan() {
            return Err(Error::ValueOutOfRange);
        }
        // SAFETY: `self.ptr` is a live `liq_result`.
        check(unsafe { sys::liq_set_output_gamma(self.ptr.as_ptr(), gamma) })
    }

    pub fn output_gamma(&self) -> f64 {
        // SAFETY: `self.ptr` is a live `liq_result`.
        unsafe { sys::liq_get_output_gamma(self.ptr.as_ptr()) }
    }

    /// Returns the palette.
    ///
    /// Remapping can improve the palette, so for the best quality call this
    /// after [`remap_into`](Self::remap_into), or use [`remap`](Self::remap)
    /// which returns both.
    pub fn palette(&mut self) -> &[Rgba] {
        // SAFETY: `self.ptr` is a live `liq_result`. The returned palette is
        // stored inside it and stays untouched until the next call that takes
        // `&mut self`. `liq_color` and `Rgba` have the same layout.
        unsafe {
            let palette = sys::liq_get_palette(self.ptr.as_ptr());
            let Some(palette) = palette.as_ref() else {
                return &[];
            };
            let count = (palette.count as usize).min(palette.entries.len());
            std::slice::from_raw_parts(palette.entries.as_ptr().cast(), count)
        }
    }

    /// Mean square error of the quantization, or `None` if it is not known
    /// (which can be the case at high speed settings before remapping).
    pub fn quantization_error(&self) -> Option<f64> {
        // SAFETY: `self.ptr` is a live `liq_result`, which this only reads.
        let error = unsafe { sys::liq_get_quantization_error(self.ptr.as_ptr()) };
        (error >= 0.0).then_some(error)
    }

    /// The quantization error expressed as a 0-100 quality, comparable to
    /// [`Attributes::set_quality`], or `None` if it is not known.
    pub fn quantization_quality(&self) -> Option<u32> {
        // SAFETY: `self.ptr` is a live `liq_result`, which this only reads.
        let quality = unsafe { sys::liq_get_quantization_quality(self.ptr.as_ptr()) };
        u32::try_from(quality).ok()
    }

    /// Remaps `image` to the palette, writing one palette index per pixel in
    /// row-major order to the first `width * height` bytes of `output`.
    ///
    /// `image` is usually the image that was quantized, but can be any image.
    pub fn remap_into(&mut self, image: &mut Image<'_>, output: &mut [u8]) -> Result<(), Error> {
        if output.len() < image.width() * image.height() {
            return Err(Error::BufferTooSmall);
        }
        // SAFETY: both pointers are live, exclusively borrowed handles, and
        // `output` is a non-empty writable buffer of the given size, which the
        // library checks against the image dimensions.
        check(unsafe {
            sys::liq_write_remapped_image(
                self.ptr.as_ptr(),
                image.ptr.as_ptr(),
                output.as_mut_ptr().cast(),
                output.len(),
            )
        })
    }

    /// Remaps `image` to the palette, returning the final palette and one
    /// palette index per pixel in row-major order.
    pub fn remap(&mut self, image: &mut Image<'_>) -> Result<(Vec<Rgba>, Vec<u8>), Error> {
        let mut indexes = vec![0; image.width() * image.height()];
        self.remap_into(image, &mut indexes)?;
        Ok((self.palette().to_vec(), indexes))
    }
}

impl Drop for QuantizationResult {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is a live `liq_result` that is not used again.
        unsafe { sys::liq_result_destroy(self.ptr.as_ptr()) }
    }
}

impl fmt::Debug for QuantizationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuantizationResult")
            .field("quantization_error", &self.quantization_error())
            .field("output_gamma", &self.output_gamma())
            .finish_non_exhaustive()
    }
}
