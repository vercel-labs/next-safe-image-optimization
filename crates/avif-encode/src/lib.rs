//! Safe AVIF encoding with the system's libavif (1.x, soname 16), loaded at runtime instead of
//! linked, so that the worker still runs (without AVIF output) where it isn't installed.
//!
//! The bindings are nsio-libavif-sys's, generated from libavif 1.0.0's header, so a field or
//! function that 1.0 doesn't have is a compile error. Loading resolves every function they declare,
//! so a library that's missing one fails to load, instead of failing when it's called.
//!
//! [`init`] loads the library, which has to happen before the worker's seccomp filters are
//! installed (they block opening files), and before the fork server forks, so that forked workers
//! inherit it. Only libaom is used to encode: it starts at most `max_threads - 1` threads, which
//! the worker starts before its sandbox (which blocks starting any more), and hands to libaom from
//! its own `pthread_create`. rav1e and SVT-AV1 start as many threads as they find cores, so the
//! library is unsupported without libaom.
//!
//! libavif only adds fields at the end of structs within a soname, and the structs it allocates
//! itself (`avifImage`, `avifEncoder`) are only accessed through pointers, so a newer library's
//! extra fields are never touched. `avifRGBImage`, which this crate allocates, is padded (see
//! `encode.rs`).

// Static musl binaries can't load libraries, so nothing is loaded there.
#![cfg_attr(
    all(target_env = "musl", target_feature = "crt-static"),
    allow(dead_code, unused_imports)
)]

mod encode;
#[cfg(any(unix, windows))]
mod loader;

use std::error::Error;
use std::fmt;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Where to look for libavif.
#[derive(Clone, Debug)]
pub enum Source {
    /// The platform's default lookup for `libavif.so.16` (Linux), `libavif.16.dylib` (macOS), or
    /// `avif.dll` (Windows). On Apple Silicon macOS, if that fails and `homebrew` is set, then
    /// Homebrew's `/opt/homebrew/lib/libavif.16.dylib`, which isn't in the default lookup.
    Default {
        homebrew: bool,
    },
    /// Only this file. On Windows, its dependencies (like `aom.dll`) are also looked up in its
    /// directory.
    Path(PathBuf),
    Disabled,
}

impl Default for Source {
    fn default() -> Self {
        Source::Default { homebrew: true }
    }
}

/// Why libavif couldn't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadErrorReason {
    Disabled,
    /// This build can't load libraries (wasm, or a static musl binary).
    UnsupportedPlatform,
    NotFound,
    MissingSymbol,
    /// Not libavif 1.x.
    UnsupportedVersion,
    /// libavif was built without libaom's encoder.
    NoAomEncoder,
}

#[derive(Clone, Debug)]
pub struct LoadError {
    pub reason: LoadErrorReason,
    pub message: String,
}

impl LoadError {
    fn new(reason: LoadErrorReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for LoadError {}

/// A loaded libavif that can encode with libaom. Only [`init`] and [`status`] create one, and it's
/// never dropped, so the library is never unloaded.
pub struct Avif {
    info: Info,
    #[cfg(any(unix, windows))]
    lib: nsio_libavif_sys::LibAvif,
}

impl fmt::Debug for Avif {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Avif").field("info", &self.info).finish()
    }
}

#[derive(Clone, Debug)]
pub struct Info {
    /// Like `1.2.1`.
    pub version: String,
    /// From `avifCodecVersions`, like `dav1d [dec]:1.5.1, aom [enc/dec]:3.12.1`.
    pub codecs: String,
    /// The name or path it was loaded from.
    pub library: String,
}

impl Avif {
    pub fn info(&self) -> &Info {
        &self.info
    }
}

static LOADED: OnceLock<Result<Avif, LoadError>> = OnceLock::new();

/// Loads libavif from `source`, once per process. Later calls (and [`status`]) return the first
/// result, whatever their `source`.
pub fn init(source: Source) -> &'static Result<Avif, LoadError> {
    LOADED.get_or_init(|| load(source))
}

/// The result of [`init`], or of loading from the default [`Source`] if it wasn't called.
pub fn status() -> &'static Result<Avif, LoadError> {
    init(Source::default())
}

fn load(source: Source) -> Result<Avif, LoadError> {
    if let Source::Disabled = source {
        return Err(LoadError::new(
            LoadErrorReason::Disabled,
            "loading libavif is disabled (the `disableLibAvif` pool option, or \
             NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF=1)",
        ));
    }
    #[cfg(all(target_env = "musl", target_feature = "crt-static"))]
    return Err(LoadError::new(
        LoadErrorReason::UnsupportedPlatform,
        "this worker is statically linked (musl), so it can't load libavif. AVIF output needs the \
         glibc worker",
    ));
    #[cfg(not(any(unix, windows)))]
    return Err(LoadError::new(
        LoadErrorReason::UnsupportedPlatform,
        "the wasm backend can't load libavif",
    ));
    #[cfg(all(
        any(unix, windows),
        not(all(target_env = "musl", target_feature = "crt-static"))
    ))]
    loader::load(source)
}

pub use crate::encode::{EncodeError, Image, Layout, Options, Subsampling};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled() {
        let err = load(Source::Disabled).unwrap_err();
        assert_eq!(err.reason, LoadErrorReason::Disabled);
    }

    #[test]
    #[cfg(all(
        any(unix, windows),
        not(all(target_env = "musl", target_feature = "crt-static"))
    ))]
    fn missing_file() {
        let err = load(Source::Path("/nonexistent/libavif.so.16".into())).unwrap_err();
        assert_eq!(err.reason, LoadErrorReason::NotFound);
        assert!(err.message.contains("/nonexistent/libavif.so.16"), "{err}");
    }
}
