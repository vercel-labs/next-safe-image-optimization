//! Checks that libwebp's allocations go through `nsio_c_malloc` and friends (see
//! `.cargo/config.toml` and `crates/alloc/src/alloc.c`), and that they're counted on macOS and
//! Windows, or with the `force-count-allocations` feature. In its own test binary, without
//! `ExitOnOom` as the global allocator, so that nothing else sets the flag or changes the count.

#[test]
fn libwebp_allocations_are_shimmed() {
    #[cfg(not(nsio_count_allocations))]
    {
        assert!(!nsio_core::was_shim_called());
        assert!(
            nsio_core::c_allocations_are_shimmed(),
            "libwebp's allocations aren't shimmed (was it built without .cargo/config.toml's CFLAGS?)"
        );
    }

    #[cfg(nsio_count_allocations)]
    {
        use nsio_core::allocated_bytes;

        assert!(
            nsio_core::c_allocations_are_shimmed(),
            "libwebp's allocations aren't shimmed (was it built without .cargo/config.toml's CFLAGS?)"
        );

        let before = allocated_bytes();

        // SAFETY: allocates 1 MiB, and frees it.
        let ptr = unsafe { libwebp_sys::WebPMalloc(1024 * 1024) };
        assert!(!ptr.is_null());
        assert!(
            allocated_bytes() - before >= 1024 * 1024,
            "libwebp's allocation wasn't counted"
        );
        unsafe { libwebp_sys::WebPFree(ptr) };
        assert_eq!(allocated_bytes(), before);
    }
}
