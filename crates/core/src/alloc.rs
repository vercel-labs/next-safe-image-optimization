use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::c_alloc::keep_c_allocator;
use crate::protocol::{EXIT_MEMORY_LIMIT, EXIT_OUT_OF_MEMORY};

/// The system allocator, but it tracks how much memory is allocated, and exits when that exceeds
/// [`set_memory_limit`] (with [`EXIT_MEMORY_LIMIT`]) or when an allocation fails (with
/// [`EXIT_OUT_OF_MEMORY`]), so that the parent can tell these apart from other crashes. The default
/// would abort, which looks like any other panic.
///
/// The C libraries that we compile (libwebp and mozjpeg) count towards the same limit (see
/// `crate::c_alloc`). libavif (loaded at runtime) allocates with `malloc` directly, which only the
/// OS-level limit (`RLIMIT_DATA`, set by the worker) covers, besides `encode::libavif_bytes`'s
/// estimate.
///
/// Fallible allocations (`try_reserve`) also exit. That's fine: the request fails either way, and
/// the worker doesn't own anything that needs cleaning up.
pub struct ExitOnOom;

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Limits the total size of live allocations, including ones made before this call.
pub fn set_memory_limit(bytes: usize) {
    keep_c_allocator();
    LIMIT.store(bytes, Ordering::Relaxed);
}

/// Exits without running `atexit` handlers or flushing stdio, which could allocate or deadlock
/// (another thread may be holding a lock). On wasm, this calls WASI's `proc_exit`.
pub fn exit_immediately(code: i32) -> ! {
    unsafe { libc::_exit(code) }
}

pub(crate) fn grow(bytes: usize) {
    let allocated = ALLOCATED
        .fetch_add(bytes, Ordering::Relaxed)
        .saturating_add(bytes);
    if allocated > LIMIT.load(Ordering::Relaxed) {
        exit_immediately(EXIT_MEMORY_LIMIT);
    }
}

/// Saturates instead of wrapping. The count is shared with the C allocator, and if C frees a
/// pointer that it didn't count, the count goes lower than Rust's live allocations, so Rust's later
/// deallocations could take it below zero. A wrapped count would make every later allocation exceed
/// the limit.
pub(crate) fn shrink(bytes: usize) {
    ALLOCATED.update(Ordering::Relaxed, Ordering::Relaxed, |allocated| {
        allocated.saturating_sub(bytes)
    });
}

/// Exits before allocating `bytes` if that would exceed the limit, so that a huge request fails with
/// [`EXIT_MEMORY_LIMIT`] instead of [`EXIT_OUT_OF_MEMORY`] (or succeeding without touching memory,
/// with overcommit).
pub(crate) fn check_room(bytes: usize) {
    if ALLOCATED.load(Ordering::Relaxed).saturating_add(bytes) > LIMIT.load(Ordering::Relaxed) {
        exit_immediately(EXIT_MEMORY_LIMIT);
    }
}

/// The total size of live allocations that are counted towards the limit (Rust's, if [`ExitOnOom`]
/// is the global allocator, and the C libraries').
#[doc(hidden)]
pub fn allocated_bytes() -> usize {
    // For `tests/c_alloc.rs`, which only calls this and the C libraries.
    keep_c_allocator();
    ALLOCATED.load(Ordering::Relaxed)
}

fn check(ptr: *mut u8) -> *mut u8 {
    if ptr.is_null() {
        exit_immediately(EXIT_OUT_OF_MEMORY);
    }
    ptr
}

unsafe impl GlobalAlloc for ExitOnOom {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        check(unsafe { System.alloc(layout) })
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        check(unsafe { System.alloc_zeroed(layout) })
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        shrink(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            grow(new_size - layout.size());
        }
        let ptr = check(unsafe { System.realloc(ptr, layout, new_size) });
        if new_size < layout.size() {
            shrink(layout.size() - new_size);
        }
        ptr
    }
}
