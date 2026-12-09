use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::protocol::{EXIT_MEMORY_LIMIT, EXIT_OUT_OF_MEMORY};

/// The system allocator, but it tracks how much memory is allocated, and exits when that exceeds
/// [`set_memory_limit`] (with [`EXIT_MEMORY_LIMIT`]) or when an allocation fails (with
/// [`EXIT_OUT_OF_MEMORY`]), so that the parent can tell these apart from other crashes. The default
/// would abort, which looks like any other panic.
///
/// The C libraries that we compile (libwebp and mozjpeg) count towards the same limit:
/// `.cargo/config.toml` redirects their `malloc`, `calloc`, `realloc`, and `free` to
/// [`nsio_c_malloc`] and friends. libavif (loaded at runtime) allocates with `malloc` directly, which
/// only the OS-level limit (`RLIMIT_DATA`, set by the worker) covers, besides `encode::libavif_bytes`'s
/// estimate.
///
/// Fallible allocations (`try_reserve`) also exit. That's fine: the request fails either way, and
/// the worker doesn't own anything that needs cleaning up.
pub struct ExitOnOom;

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Limits the total size of live allocations, including ones made before this call.
pub fn set_memory_limit(bytes: usize) {
    LIMIT.store(bytes, Ordering::Relaxed);
}

/// Exits without running `atexit` handlers or flushing stdio, which could allocate or deadlock
/// (another thread may be holding a lock). On wasm, this calls WASI's `proc_exit`.
pub fn exit_immediately(code: i32) -> ! {
    unsafe { libc::_exit(code) }
}

fn grow(bytes: usize) {
    let allocated = ALLOCATED
        .fetch_add(bytes, Ordering::Relaxed)
        .saturating_add(bytes);
    if allocated > LIMIT.load(Ordering::Relaxed) {
        exit_immediately(EXIT_MEMORY_LIMIT);
    }
}

fn shrink(bytes: usize) {
    ALLOCATED.fetch_sub(bytes, Ordering::Relaxed);
}

/// The total size of live allocations that are counted towards the limit (Rust's, if [`ExitOnOom`]
/// is the global allocator, and the C libraries'). For tests.
#[doc(hidden)]
pub fn allocated_bytes() -> usize {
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

// The C libraries' allocator. `.cargo/config.toml` compiles every C dependency with
// `-Dmalloc=nsio_c_malloc` (and the same for `calloc`, `realloc`, and `free`), so libwebp and
// mozjpeg call these instead. That includes their system headers, which then declare these
// functions with libc's signatures (on Windows, without `dllimport`, because the CRT is static).
//
// They count each allocation's usable size, which `free` can look up again, instead of storing the
// size in a header. So a pointer that's allocated on one side of the redirect and freed on the other
// (which shouldn't happen) only makes the count drift, instead of corrupting the heap. For the same
// reason, `free` never lets the count wrap around.
//
// Like `ExitOnOom`, these exit (instead of returning null) when an allocation exceeds the limit or
// fails, so libwebp's and mozjpeg's out-of-memory paths never run.

unsafe extern "C" {
    #[cfg(any(target_os = "linux", target_os = "wasi"))]
    fn malloc_usable_size(ptr: *mut c_void) -> usize;
    #[cfg(target_vendor = "apple")]
    fn malloc_size(ptr: *const c_void) -> usize;
    #[cfg(windows)]
    fn _msize(ptr: *mut c_void) -> usize;
}

/// # Safety
///
/// `ptr` is a live allocation from `malloc`, `calloc`, or `realloc` (not null).
unsafe fn usable_size(ptr: *mut c_void) -> usize {
    #[cfg(any(target_os = "linux", target_os = "wasi"))]
    return unsafe { malloc_usable_size(ptr) };
    #[cfg(target_vendor = "apple")]
    return unsafe { malloc_size(ptr) };
    #[cfg(windows)]
    return unsafe { _msize(ptr) };
}

/// Exits before allocating `bytes` if that would exceed the limit, so that a huge request fails with
/// [`EXIT_MEMORY_LIMIT`] instead of [`EXIT_OUT_OF_MEMORY`] (or succeeding without touching memory,
/// with overcommit).
fn check_room(bytes: usize) {
    if ALLOCATED.load(Ordering::Relaxed).saturating_add(bytes) > LIMIT.load(Ordering::Relaxed) {
        exit_immediately(EXIT_MEMORY_LIMIT);
    }
}

/// Counts a new allocation of `requested` bytes, or exits if it failed.
///
/// # Safety
///
/// `ptr` was just returned by `malloc`, `calloc`, or `realloc`.
unsafe fn counted(ptr: *mut c_void, requested: usize) -> *mut c_void {
    if ptr.is_null() {
        // `malloc(0)` may return null.
        if requested == 0 {
            return ptr;
        }
        exit_immediately(EXIT_OUT_OF_MEMORY);
    }
    grow(unsafe { usable_size(ptr) });
    ptr
}

fn shrink_saturating(bytes: usize) {
    ALLOCATED.update(Ordering::Relaxed, Ordering::Relaxed, |allocated| {
        allocated.saturating_sub(bytes)
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nsio_c_malloc(size: usize) -> *mut c_void {
    check_room(size);
    unsafe { counted(libc::malloc(size), size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nsio_c_calloc(count: usize, size: usize) -> *mut c_void {
    // On overflow, `calloc` fails, which exits.
    let requested = count.saturating_mul(size);
    check_room(requested);
    unsafe { counted(libc::calloc(count, size), requested) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nsio_c_realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    if ptr.is_null() {
        return unsafe { nsio_c_malloc(size) };
    }
    let old = unsafe { usable_size(ptr) };
    check_room(size.saturating_sub(old));
    let new = unsafe { libc::realloc(ptr, size) };
    if new.is_null() {
        if size == 0 {
            // glibc frees `ptr`, and returns null.
            shrink_saturating(old);
            return new;
        }
        // `ptr` is still allocated, but nothing will free it.
        exit_immediately(EXIT_OUT_OF_MEMORY);
    }
    let new_size = unsafe { usable_size(new) };
    if new_size >= old {
        grow(new_size - old);
    } else {
        shrink_saturating(old - new_size);
    }
    new
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nsio_c_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        shrink_saturating(unsafe { usable_size(ptr) });
        unsafe { libc::free(ptr) };
    }
}
