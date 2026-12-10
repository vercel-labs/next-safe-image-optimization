//! Checks that libwebp's and mozjpeg's allocations are counted (see `.cargo/config.toml` and
//! `crates/core/src/c_alloc.rs`). In its own test binary, without `ExitOnOom` as the global allocator,
//! so that only the C libraries change the count, and nothing else runs at the same time.

use nsio_core::allocated_bytes;

#[test]
fn c_allocations_are_counted() {
    let before = allocated_bytes();

    // SAFETY: allocates 1 MiB, and frees it.
    let ptr = unsafe { libwebp_sys::WebPMalloc(1024 * 1024) };
    assert!(!ptr.is_null());
    assert!(
        allocated_bytes() - before >= 1024 * 1024,
        "libwebp's allocation wasn't counted (was it built without .cargo/config.toml's CFLAGS?)"
    );
    unsafe { libwebp_sys::WebPFree(ptr) };
    assert_eq!(allocated_bytes(), before);

    // libjpeg's memory manager allocates its pools with `malloc` (`jmemnobs.c`).
    let compress = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
    assert!(
        allocated_bytes() > before,
        "mozjpeg's allocations weren't counted (was it built without .cargo/config.toml's CFLAGS?)"
    );
    drop(compress);
    assert_eq!(allocated_bytes(), before);
}
