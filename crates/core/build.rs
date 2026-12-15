//! `cfg(nsio_count_allocations)`, the same as nsio-alloc's (see `crates/alloc/build.rs`), which
//! decides it and passes it here as `DEP_NSIO_ALLOC_COUNT_ALLOCATIONS`.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(nsio_count_allocations)");
    println!("cargo::rerun-if-env-changed=DEP_NSIO_ALLOC_COUNT_ALLOCATIONS");
    if std::env::var_os("DEP_NSIO_ALLOC_COUNT_ALLOCATIONS").is_some() {
        println!("cargo::rustc-cfg=nsio_count_allocations");
    }
}
