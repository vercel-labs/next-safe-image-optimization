//! Decoding, processing, and encoding. This runs in a worker process (or a wasm instance), never in
//! the Node process itself. See `crates/worker` and `crates/wasm`.

#![deny(clippy::all)]

mod color;
mod decode;
mod encode;
mod error;
mod limits;
mod ops;
mod orientation;
mod pipeline;
pub mod protocol;
mod request;

#[cfg(nsio_count_allocations)]
#[doc(hidden)]
pub use nsio_alloc::allocated_bytes;
#[cfg(not(nsio_count_allocations))]
#[doc(hidden)]
pub use nsio_alloc::was_shim_called;
pub use nsio_alloc::{ExitOnOom, exit_immediately, set_memory_limit};

/// Whether the C libraries allocate through `nsio_c_malloc` and friends. They don't if the build
/// didn't use `.cargo/config.toml`'s `CFLAGS` (cargo only reads it when run from inside the repo,
/// and a `CFLAGS_<target>` with `-U` would undo it). Then, where allocations are counted, the limit
/// wouldn't cover them, and elsewhere, a failed allocation would go to libjpeg's error handler,
/// which panics (a crash, not a memory error). The native worker checks this at startup, and the
/// wasm module on its first request. Where allocations are counted, only reliable while no other
/// thread allocates.
pub fn c_allocations_are_shimmed() -> bool {
    nsio_alloc::c_allocations_are_shimmed(
        // SAFETY: allocates 1 byte (through `malloc`), which the next closure frees.
        || unsafe { libwebp_sys::WebPMalloc(1) },
        |ptr| unsafe { libwebp_sys::WebPFree(ptr) },
    )
}
/// Loads libavif for AVIF output. The worker calls this at startup, before its sandbox is on.
/// Otherwise, it's loaded from the default location on first use.
pub use nsio_avif_encode::{Source as AvifSource, init as init_avif};
