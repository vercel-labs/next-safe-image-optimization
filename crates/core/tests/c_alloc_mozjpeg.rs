//! Checks that mozjpeg's allocations go through `nsio_c_malloc` and friends (see
//! `.cargo/config.toml` and `crates/alloc/src/alloc.c`), and that they're counted on macOS and
//! Windows, or with the `force-count-allocations` feature. In its own test binary, without
//! `ExitOnOom` as the global allocator, so that nothing else sets the flag or changes the count.

#[test]
fn mozjpeg_allocations_are_shimmed() {
    #[cfg(not(nsio_count_allocations))]
    {
        assert!(!nsio_core::was_shim_called());
        // libjpeg's memory manager allocates its pools with `malloc` (`jmemnobs.c`).
        drop(mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB));
        assert!(
            nsio_core::was_shim_called(),
            "mozjpeg's allocations aren't shimmed (was it built without .cargo/config.toml's CFLAGS?)"
        );
    }

    #[cfg(nsio_count_allocations)]
    {
        use nsio_core::allocated_bytes;

        let before = allocated_bytes();

        // libjpeg's memory manager allocates its pools with `malloc` (`jmemnobs.c`).
        let compress = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
        assert!(
            allocated_bytes() > before,
            "mozjpeg's allocations weren't counted (was it built without .cargo/config.toml's CFLAGS?)"
        );
        drop(compress);
        assert_eq!(allocated_bytes(), before);
    }
}
