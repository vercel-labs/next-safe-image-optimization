use serde::Deserialize;
use typeshare_annotation::typeshare;

use crate::alloc::memory_limit;
use crate::decode::InputFormat;
use crate::error::{Error, Result};

/// Same as sharp's default `limitInputPixels`.
pub const DEFAULT_INPUT_PIXELS: u64 = 0x3FFF * 0x3FFF;
/// The pool's default `limitMemoryBytes` (`DEFAULT_LIMIT_MEMORY_BYTES` in `packages/nsio/index.ts`),
/// for a worker that wasn't given one, like in tests. Same as `image::Limits::default()`.
pub const DEFAULT_MEMORY: u64 = 512 * 1024 * 1024;
pub const DEFAULT_OUTPUT_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Limits {
    /// Maximum `width * height` of the input image.
    pub input_pixels: u64,
    /// The worker's memory limit (`set_memory_limit`), which the OS, the wasm memory, or
    /// `ExitOnOom` enforces. Also passed to `image`'s decoders, and checked against the output size
    /// (and on macOS and Windows, libavif's estimated memory), for a clearer error before
    /// allocating.
    pub memory: u64,
    /// Maximum size in bytes of the encoded image. The parent also enforces it, when it reads the
    /// response.
    pub output_bytes: u64,
    /// Checked right after detecting the format, before any decoding.
    pub input_formats: Vec<InputFormat>,
    pub animated: Animated,
}

/// What to do with animated input. A future mode may keep every frame when the output format
/// supports animation (e.g. GIF or WebP), which would decode with `image`'s
/// `AnimationDecoder::into_frames`.
#[typeshare]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Animated {
    /// Decode only the first frame.
    FirstFrame,
    /// Reject animated input with `ERR_ANIMATED`, before decoding any pixels (see
    /// `decode::raster_decoder`).
    Reject,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            input_pixels: DEFAULT_INPUT_PIXELS,
            memory: memory_limit(),
            output_bytes: DEFAULT_OUTPUT_BYTES,
            input_formats: InputFormat::DEFAULT_ALLOWED.to_vec(),
            animated: Animated::FirstFrame,
        }
    }
}

impl Limits {
    pub fn check_format(&self, format: InputFormat) -> Result<()> {
        if !self.input_formats.contains(&format) {
            let allowed: Vec<_> = self.input_formats.iter().map(|f| f.name()).collect();
            return Err(Error::UnsupportedInputFormat(format!(
                "input is {}, which is not one of the allowed input formats ({})",
                format.name(),
                allowed.join(", ")
            )));
        }
        Ok(())
    }

    pub fn check_input_pixels(&self, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Error::Decode("image has zero width or height".into()));
        }
        let pixels = u64::from(width) * u64::from(height);
        if pixels > self.input_pixels {
            return Err(Error::InputPixelsExceeded(format!(
                "input image is {width}x{height} ({pixels} pixels), which exceeds the limit of \
                 {} pixels",
                self.input_pixels
            )));
        }
        Ok(())
    }

    /// For libavif's estimated memory, where nothing else limits it (see
    /// `encode::avif::libavif_bytes`).
    #[cfg(not(any(target_os = "linux", target_os = "wasi")))]
    pub fn check_alloc(&self, bytes: u64) -> Result<()> {
        if bytes > self.memory {
            return Err(Error::MemoryExceeded(format!(
                "processing is estimated to require {bytes} bytes, which exceeds the memory limit \
                 of {} bytes",
                self.memory
            )));
        }
        Ok(())
    }

    /// Dimensions are floats because computed sizes can overflow `u32`.
    pub fn check_output(&self, width: f64, height: f64, channels: u8) -> Result<()> {
        let bytes = width * height * f64::from(channels);
        let max_dim = f64::from(u32::MAX);
        if bytes.is_nan() || bytes > self.memory as f64 || width > max_dim || height > max_dim {
            return Err(Error::MemoryExceeded(format!(
                "output image would be {width}x{height}, which exceeds the memory limit of {} bytes",
                self.memory
            )));
        }
        Ok(())
    }

    pub fn check_output_bytes(&self, bytes: usize) -> Result<()> {
        if bytes as u64 > self.output_bytes {
            return Err(Error::OutputBytesExceeded(format!(
                "output image is {bytes} bytes, which exceeds the output limit of {} bytes",
                self.output_bytes
            )));
        }
        Ok(())
    }

    pub fn image_limits(&self) -> image::Limits {
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(self.memory);
        limits
    }
}
