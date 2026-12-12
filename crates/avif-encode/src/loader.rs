//! Finds and loads libavif, and checks that it can be used.

use std::error::Error;
use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};

use nsio_libavif_sys as sys;

use crate::{Avif, Info, LoadError, LoadErrorReason, Source};

#[cfg(unix)]
type Library = libloading::os::unix::Library;
#[cfg(windows)]
type Library = libloading::os::windows::Library;

/// The names to try, in order. `true` if it's a path (not looked up).
fn candidates(source: &Source) -> Vec<(PathBuf, bool)> {
    match source {
        Source::Path(path) => vec![(path.clone(), true)],
        Source::Default { homebrew } => {
            let mut names = vec![(PathBuf::from(default_name()), false)];
            // Homebrew's prefix on Intel Macs is `/usr/local`, which the default lookup includes.
            if *homebrew && cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                names.push((PathBuf::from("/opt/homebrew/lib/libavif.16.dylib"), true));
            }
            names
        }
        Source::Disabled => Vec::new(),
    }
}

fn default_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "libavif.16.dylib"
    } else if cfg!(windows) {
        // vcpkg's name, without a version (unlike other platforms' sonames).
        "avif.dll"
    } else {
        "libavif.so.16"
    }
}

#[cfg(unix)]
fn open(name: &Path, _is_path: bool) -> Result<Library, libloading::Error> {
    use libloading::os::unix::{RTLD_LOCAL, RTLD_NOW};

    // `RTLD_NOW` resolves every symbol (including in libavif's dependencies) now, instead of on
    // first use, which could be after the sandbox is on. `RTLD_LOCAL` keeps its symbols out of the
    // global namespace.
    // SAFETY: libavif's (and its dependencies') initializers don't have requirements.
    unsafe { Library::open(Some(name), RTLD_NOW | RTLD_LOCAL) }
}

#[cfg(windows)]
fn open(name: &Path, is_path: bool) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    };

    // SAFETY: as above.
    unsafe {
        if is_path {
            // Dependencies (like vcpkg's `aom.dll`) are usually next to it.
            Library::load_with_flags(
                name,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        } else {
            Library::new(name)
        }
    }
}

pub fn load(source: Source) -> Result<Avif, LoadError> {
    let mut failures = Vec::new();
    for (name, is_path) in candidates(&source) {
        // Only lossy (for a path that isn't UTF-8) in messages: the loader gets the path itself.
        let display = name.display().to_string();
        let library = match open(&name, is_path) {
            Ok(library) => library,
            Err(err) => {
                failures.push(format!("{display} ({err})"));
                continue;
            }
        };
        return check(display, library);
    }
    Err(LoadError::new(
        LoadErrorReason::NotFound,
        format!(
            "couldn't load libavif: {}. AVIF output needs libavif 1.x with libaom installed, or \
             NEXT_SAFE_IMAGE_OPTIMIZATION_LIBAVIF_PATH set to its path",
            failures.join(", ")
        ),
    ))
}

fn check(name: String, library: Library) -> Result<Avif, LoadError> {
    // SAFETY: We validate `avifVersion()` (below, assumed stable/safe), so we'll discard any
    // incorrectly typed symbol pointers due to a version mismatch before they can be used.
    //
    // Unload on drop: An error during the version check may cause this library to be unloaded, but
    // no threads should be created and no atexit handlers should be registered by `avifVersion`.
    let lib = unsafe { sys::LibAvif::from_library(library) }.map_err(|err| {
        // libloading's own message is only "dlsym failed". Its source is the platform's, which
        // names the symbol (except on Windows).
        let detail = match err.source() {
            Some(source) => format!("{err}: {source}"),
            None => err.to_string(),
        };
        LoadError::new(
            LoadErrorReason::MissingSymbol,
            format!("{name} isn't libavif 1.x ({detail})"),
        )
    })?;

    // SAFETY: libavif returns a static string. This ABI assumed to be stable across future major
    // versions. It has been stable since 0.1.0.
    let version = unsafe { CStr::from_ptr(lib.avifVersion()) }
        .to_string_lossy()
        .into_owned();

    // we must check the version before calling any other APIs to ensure the ABI is compatible
    if version.split('.').next() != Some("1") {
        return Err(LoadError::new(
            LoadErrorReason::UnsupportedVersion,
            format!("{name} is libavif {version}, but AVIF output needs libavif 1.x"),
        ));
    }

    let mut codecs = [0 as c_char; 256];
    // SAFETY: the buffer is 256 bytes, which it requires, and it's always null-terminated.
    let codecs = unsafe {
        lib.avifCodecVersions(codecs.as_mut_ptr());
        CStr::from_ptr(codecs.as_ptr())
    }
    .to_string_lossy()
    .into_owned();

    // `avifCodecFlag` is signed on MSVC, but the argument is a `uint32_t`.
    let can_encode = sys::AVIF_CODEC_FLAG_CAN_ENCODE as sys::avifCodecFlags;
    // SAFETY: just a lookup, which returns a static string or null.
    let aom = unsafe { lib.avifCodecName(sys::AVIF_CODEC_CHOICE_AOM, can_encode) };
    if aom.is_null() {
        return Err(LoadError::new(
            LoadErrorReason::NoAomEncoder,
            format!(
                "{name} (libavif {version}) is required to support libaom, but it has: {codecs})"
            ),
        ));
    }

    Ok(Avif {
        info: Info {
            version,
            codecs,
            library: name,
        },
        lib,
    })
}
