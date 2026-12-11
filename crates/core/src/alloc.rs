use std::alloc::{GlobalAlloc, Layout, System};

use crate::protocol::EXIT_OUT_OF_MEMORY;

// defined in alloc.c
unsafe extern "C" {
    fn nsio_alloc_set_limit(bytes: usize);
    fn nsio_alloc_allocated_bytes() -> usize;
    fn nsio_alloc_grow(bytes: usize);
    fn nsio_alloc_shrink(bytes: usize);
}

/// The system allocator, but it tracks how much memory is allocated, and exits when that exceeds
/// [`set_memory_limit`] (with [`EXIT_MEMORY_LIMIT`](crate::protocol::EXIT_MEMORY_LIMIT)) or when an
/// allocation fails (with [`EXIT_OUT_OF_MEMORY`]), so that the parent can tell these apart from
/// other crashes. The default would abort, which looks like any other panic.
///
/// The C libraries that we compile (libwebp and mozjpeg) count towards the same limit (see
/// `src/alloc.c`, which holds the shared counters and is linked with `+whole-archive` so
/// `nsio_c_malloc` and friends are always available to the C libraries). libavif (loaded at
/// runtime) allocates with `malloc` directly, which only the OS-level limit (`RLIMIT_DATA`, set by
/// the worker) covers, besides `encode::libavif_bytes`'s estimate.
///
/// Fallible allocations (`try_reserve`) also exit. That's fine: the request fails either way, and
/// the worker doesn't own anything that needs cleaning up.
pub struct ExitOnOom;

/// Limits the total size of live allocations, including ones made before this call.
pub fn set_memory_limit(bytes: usize) {
    unsafe { nsio_alloc_set_limit(bytes) };
}

/// Exits without running `atexit` handlers or flushing stdio, which could allocate or deadlock
/// (another thread may be holding a lock). On wasm, this calls WASI's `proc_exit`.
pub fn exit_immediately(code: i32) -> ! {
    unsafe { libc::_exit(code) }
}

/// The total size of live allocations that are counted towards the limit (Rust's, if [`ExitOnOom`]
/// is the global allocator, and the C libraries').
#[doc(hidden)]
pub fn allocated_bytes() -> usize {
    unsafe { nsio_alloc_allocated_bytes() }
}

/// Whether the C libraries' allocations count towards the limit. They don't if the build didn't use
/// `.cargo/config.toml`'s `CFLAGS` (cargo only reads it when run from inside the repo, and a
/// `CFLAGS_<target>` with `-U` would undo it). The native worker checks this at startup, and the
/// wasm module on its first request. Only reliable while no other thread allocates.
pub fn c_allocations_are_counted() -> bool {
    let before = allocated_bytes();
    // SAFETY: allocates 1 byte, and frees it.
    let ptr = unsafe { libwebp_sys::WebPMalloc(1) };
    let counted = allocated_bytes() > before;
    unsafe { libwebp_sys::WebPFree(ptr) };
    counted
}

fn check(ptr: *mut u8) -> *mut u8 {
    if ptr.is_null() {
        exit_immediately(EXIT_OUT_OF_MEMORY);
    }
    ptr
}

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
