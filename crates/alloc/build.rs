//! `cfg(nsio_count_allocations)`: `ExitOnOom` counts allocations and enforces the memory limit, and
//! `src/alloc.c` counts the C libraries' allocations. Always on macOS and Windows, which have no
//! usable OS-level memory limit. On Linux (`RLIMIT_DATA`) and wasm (the memory's maximum), only with
//! the `force-count-allocations` feature. Dependents' build scripts see the decision as
//! `DEP_NSIO_ALLOC_COUNT_ALLOCATIONS` (see `links` in `Cargo.toml`).

fn main() {
    println!("cargo::rustc-check-cfg=cfg(nsio_count_allocations)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let has_os_limit = matches!(os.as_str(), "linux" | "wasi");
    let count_allocations =
        !has_os_limit || std::env::var_os("CARGO_FEATURE_FORCE_COUNT_ALLOCATIONS").is_some();
    if count_allocations {
        println!("cargo::rustc-cfg=nsio_count_allocations");
        println!("cargo::metadata=count_allocations=1");
    }

    // We could implement `src/alloc.c` in Rust if it supported `+whole-archive` for rlibs:
    // <https://github.com/rust-lang/rust/issues/108081>
    // But: These are tiny stubs, so it's reasonable to implement it in c.
    println!("cargo::rerun-if-changed=src/alloc.c");
    let mut build = cc::Build::new();
    build
        .file("src/alloc.c")
        .std("c11")
        .link_lib_modifier("+whole-archive");
    if count_allocations {
        build.define("NSIO_COUNT_ALLOCATIONS", None);
    }
    let compiler = build.get_compiler();
    if compiler.is_like_msvc() && !compiler.is_like_clang_cl() {
        build.flag("/experimental:c11atomics");
    }
    build.compile("nsio_alloc");
}
