//! The C libraries' allocator. `.cargo/config.toml` compiles libwebp and mozjpeg with
//! `-Dmalloc=nsio_c_malloc` (and the same for `calloc`, `realloc`, and `free`), so their allocations
//! count towards the same limit as Rust's (`crate::alloc`).
//!
//! Each allocation counts its usable size, which `free` can look up again, so there's no header. A
//! pointer allocated on one side of the redirect and freed on the other only makes the count drift.
//!
//! Like `ExitOnOom`, these exit instead of returning null.

use std::ffi::c_void;

use crate::alloc::{allocated_bytes, check_room, grow, shrink};
use crate::exit_immediately;
use crate::protocol::EXIT_OUT_OF_MEMORY;

/// Whether the C libraries' allocations count towards the limit. They don't if the build didn't use
/// `.cargo/config.toml`'s `CFLAGS` (cargo only reads it when run from inside the repo, and a
/// `CFLAGS_<target>` with `-U` would undo it). The native worker checks this at
/// startup, and the wasm module on its first request. Only reliable while no other thread allocates.
pub fn c_allocations_are_counted() -> bool {
    keep_c_allocator();
    let before = allocated_bytes();
    // SAFETY: allocates 1 byte, and frees it.
    let ptr = unsafe { libwebp_sys::WebPMalloc(1) };
    let counted = allocated_bytes() > before;
    unsafe { libwebp_sys::WebPFree(ptr) };
    counted
}

/// Makes sure the linker keeps `nsio_c_malloc` and friends: otherwise only the C libraries refer to
/// them, and those come after this crate on the command line.
pub(crate) fn keep_c_allocator() {
    std::hint::black_box([
        nsio_c_malloc as *const (),
        nsio_c_calloc as *const (),
        nsio_c_realloc as *const (),
        nsio_c_free as *const (),
    ]);
}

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
    if size == 0 {
        // Like glibc. Elsewhere (macOS, musl), `realloc(ptr, 0)` allocates a minimal block, so null
        // would mean it failed, and `ptr` is still allocated.
        unsafe { nsio_c_free(ptr) };
        return std::ptr::null_mut();
    }
    let old = unsafe { usable_size(ptr) };
    check_room(size.saturating_sub(old));
    let new = unsafe { libc::realloc(ptr, size) };
    if new.is_null() {
        // `ptr` is still allocated, but nothing will free it.
        exit_immediately(EXIT_OUT_OF_MEMORY);
    }
    let new_size = unsafe { usable_size(new) };
    if new_size >= old {
        grow(new_size - old);
    } else {
        shrink(old - new_size);
    }
    new
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nsio_c_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        shrink(unsafe { usable_size(ptr) });
        unsafe { libc::free(ptr) };
    }
}
