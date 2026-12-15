//! The worker's memory limit (the pool's `limitMemoryBytes`), set once at startup with
//! [`set_memory_limit`].
//!
//! Where the platform can enforce it, it does: `RLIMIT_DATA` on Linux (set by the worker), and the
//! memory's maximum size on wasm (set by JS). Elsewhere (macOS and Windows), [`ExitOnOom`] counts
//! live allocations and enforces it, including the C libraries' (libwebp, mozjpeg, and
//! libimagequant, see `src/alloc.c`, which holds the shared counters and is linked with
//! `+whole-archive`). The `force-count-allocations` feature also counts them on Linux and wasm
//! (`cfg(nsio_count_allocations)`, see `build.rs`), on top of the platform's limit. Either way, the
//! per-request checks (nsio-core's `Limits::memory`) use the same number.
//!
//! Any crate that compiles C code with `.cargo/config.toml`'s `CFLAGS` (which redirect `malloc` and
//! friends to `nsio_c_malloc`) must link this crate, or the link fails. Tests do that with
//! `use nsio_alloc as _;`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

/// An allocation failed, or exceeded the limit. Also defined in `src/alloc.c`. nsio-core's
/// `protocol` (which exports it to the JS wrapper) checks that its copy matches.
pub const EXIT_OUT_OF_MEMORY: i32 = 86;

/// The pool's default `limitMemoryBytes` (`DEFAULT_LIMIT_MEMORY_BYTES` in `packages/nsio/index.ts`),
/// for a worker that wasn't given one, like in tests. Same as `image::Limits::default()`.
pub const DEFAULT_MEMORY: u64 = 512 * 1024 * 1024;

// defined in alloc.c
#[cfg(nsio_count_allocations)]
unsafe extern "C" {
    fn nsio_alloc_set_limit(bytes: usize);
    fn nsio_alloc_allocated_bytes() -> usize;
    fn nsio_alloc_grow(bytes: usize);
    fn nsio_alloc_shrink(bytes: usize);
}

// defined in alloc.c
#[cfg(not(nsio_count_allocations))]
unsafe extern "C" {
    fn nsio_c_was_shim_called() -> bool;
}

static LIMIT: AtomicU64 = AtomicU64::new(DEFAULT_MEMORY);

/// Sets the memory limit in bytes, or removes it with 0. Where it counts allocations, [`ExitOnOom`]
/// then enforces it, counting allocations made before this call too.
pub fn set_memory_limit(bytes: u64) {
    let bytes = if bytes == 0 { u64::MAX } else { bytes };
    LIMIT.store(bytes, Ordering::Relaxed);
    #[cfg(nsio_count_allocations)]
    unsafe {
        nsio_alloc_set_limit(usize::try_from(bytes).unwrap_or(usize::MAX));
    }
}

/// The limit from [`set_memory_limit`] (`u64::MAX` for none), or [`DEFAULT_MEMORY`].
pub fn memory_limit() -> u64 {
    LIMIT.load(Ordering::Relaxed)
}

/// Exits without running `atexit` handlers or flushing stdio, which could allocate or deadlock
/// (another thread may be holding a lock). On wasm, this calls WASI's `proc_exit`.
pub fn exit_immediately(code: i32) -> ! {
    unsafe { libc::_exit(code) }
}

/// The total size of live allocations that are counted towards the limit (Rust's, if [`ExitOnOom`]
/// is the global allocator, and the C libraries').
#[cfg(nsio_count_allocations)]
#[doc(hidden)]
pub fn allocated_bytes() -> usize {
    unsafe { nsio_alloc_allocated_bytes() }
}

/// Whether the C libraries have called `nsio_c_malloc` (where allocations are counted,
/// [`allocated_bytes`] shows this instead).
#[cfg(not(nsio_count_allocations))]
#[doc(hidden)]
pub fn was_shim_called() -> bool {
    unsafe { nsio_c_was_shim_called() }
}

/// Whether a C library allocates through `nsio_c_malloc` and friends: `malloc` makes an allocation
/// in that library (through its `malloc`), which `free` frees. See nsio-core's
/// `c_allocations_are_shimmed`. Where allocations are counted, only reliable while no other thread
/// allocates.
pub fn c_allocations_are_shimmed(
    malloc: impl FnOnce() -> *mut c_void,
    free: impl FnOnce(*mut c_void),
) -> bool {
    #[cfg(nsio_count_allocations)]
    let before = allocated_bytes();
    let ptr = malloc();
    #[cfg(nsio_count_allocations)]
    let shimmed = allocated_bytes() > before;
    #[cfg(not(nsio_count_allocations))]
    let shimmed = was_shim_called();
    free(ptr);
    shimmed
}

/// The system allocator, but it exits with [`EXIT_OUT_OF_MEMORY`] when an allocation fails, so that
/// the parent can tell that apart from other crashes (the default would abort, which looks like any
/// other panic). Where it counts allocations (macOS and Windows, or the `force-count-allocations`
/// feature), it also exits with [`EXIT_OUT_OF_MEMORY`] when live allocations would exceed
/// [`set_memory_limit`].
///
/// Fallible allocations (`try_reserve`) also exit. That's fine: the request fails either way, and
/// the worker doesn't own anything that needs cleaning up.
pub struct ExitOnOom;

fn check(ptr: *mut u8) -> *mut u8 {
    if ptr.is_null() {
        exit_immediately(EXIT_OUT_OF_MEMORY);
    }
    ptr
}

#[cfg(not(nsio_count_allocations))]
unsafe impl GlobalAlloc for ExitOnOom {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        check(unsafe { System.alloc(layout) })
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        check(unsafe { System.alloc_zeroed(layout) })
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        check(unsafe { System.realloc(ptr, layout, new_size) })
    }
}

#[cfg(nsio_count_allocations)]
unsafe impl GlobalAlloc for ExitOnOom {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { nsio_alloc_grow(layout.size()) };
        check(unsafe { System.alloc(layout) })
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { nsio_alloc_grow(layout.size()) };
        check(unsafe { System.alloc_zeroed(layout) })
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        unsafe { nsio_alloc_shrink(layout.size()) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            unsafe { nsio_alloc_grow(new_size - layout.size()) };
        }
        let ptr = check(unsafe { System.realloc(ptr, layout, new_size) });
        if new_size < layout.size() {
            unsafe { nsio_alloc_shrink(layout.size() - new_size) };
        }
        ptr
    }
}
