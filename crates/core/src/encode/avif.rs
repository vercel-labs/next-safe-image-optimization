//! AVIF via the system's libavif (C, with libaom), loaded at runtime by `nsio-avif-encode`. The
//! worker loads it at startup (`init_avif`), before its sandbox is on. Decoding never uses it (see
//! `decode/avif.rs`).

use std::sync::atomic::{AtomicU32, Ordering};

use image::DynamicImage;
use nsio_avif_encode::{Image, Layout, Options, Subsampling};

use crate::encode::check_dimensions;
use crate::error::{Error, Result};

#[derive(Clone, Debug)]
pub struct AvifSpec {
    /// 1-100
    pub quality: u8,
    /// 0 (fastest) to 9 (slowest).
    pub effort: u8,
    /// 4:2:0 instead of 4:4:4.
    pub subsample: bool,
    pub lossless: bool,
}

impl Default for AvifSpec {
    fn default() -> Self {
        // Same as sharp.
        Self {
            quality: 50,
            effort: 4,
            subsample: false,
            lossless: false,
        }
    }
}

static MAX_THREADS: AtomicU32 = AtomicU32::new(1);

/// How many threads libaom may use for each image (the `maxThreadsPerImage` pool option). The
/// worker sets this at startup, and on Linux, starts the threads before its sandbox (see
/// `crates/worker/src/thread_pool.rs`). The wasm module can't start threads, so it never calls this.
pub fn set_max_threads_per_image(threads: u32) {
    MAX_THREADS.store(threads.max(1), Ordering::Relaxed);
}

/// AV1's largest frame.
const MAX_DIMENSION: u32 = 65536;

pub fn encode(img: DynamicImage, spec: &AvifSpec) -> Result<(Vec<u8>, u8)> {
    let avif = nsio_avif_encode::status()
        .as_ref()
        .map_err(|err| Error::UnsupportedOutputFormat(format!("AVIF: {err}")))?;
    check_dimensions(&img, MAX_DIMENSION, "AVIF")?;
    let layout = match img {
        DynamicImage::ImageLuma8(_) => Layout::Gray,
        DynamicImage::ImageLumaA8(_) => Layout::GrayAlpha,
        DynamicImage::ImageRgb8(_) => Layout::Rgb,
        _ => Layout::Rgba,
    };
    let image = Image {
        width: img.width(),
        height: img.height(),
        layout,
        pixels: img.as_bytes(),
    };
    let options = Options {
        quality: spec.quality,
        effort: spec.effort,
        subsampling: if spec.subsample {
            Subsampling::Yuv420
        } else {
            Subsampling::Yuv444
        },
        lossless: spec.lossless,
        max_threads: MAX_THREADS.load(Ordering::Relaxed),
    };
    let data = avif
        .encode(&image, &options)
        .map_err(|err| Error::Encode(err.to_string()))?;
    Ok((data, layout.channels() as u8))
}
