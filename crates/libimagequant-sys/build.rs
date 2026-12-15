//! Compiles vendor/libimagequant (a git submodule), and generates `$OUT_DIR/bindings.rs` from its
//! header.

use std::env;
use std::path::PathBuf;

use bindgen::{EnumVariation, RustEdition, RustTarget};

const SOURCES: &[&str] = &[
    "blur.c",
    "libimagequant.c",
    "mediancut.c",
    "mempool.c",
    "nearest.c",
    "pam.c",
    "viter.c",
];

fn main() {
    let vendor =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"))
            .join("../../vendor/libimagequant");
    let header = vendor.join("libimagequant.h");
    if !header.exists() {
        panic!(
            "{} not found; run `git submodule update --init --recursive`",
            header.display()
        );
    }

    println!("cargo::rerun-if-changed=build.rs");
    // A directory is checked recursively, so this covers the internal headers that the sources
    // include, not just `libimagequant.h`.
    println!("cargo::rerun-if-changed={}", vendor.display());
    // How clang-sys finds libclang. A different libclang can generate different bindings.
    for var in ["LIBCLANG_PATH", "LLVM_CONFIG_PATH", "CLANG_PATH"] {
        println!("cargo::rerun-if-env-changed={var}");
    }

    // Mirrors the flags in vendor/libimagequant/meson.build.
    let mut build = cc::Build::new();
    build
        .files(SOURCES.iter().map(|f| vendor.join(f)))
        .include(&vendor)
        .std("c99")
        .define("NDEBUG", "1")
        .warnings(false);
    if env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH is set") == "x86_64" {
        build.define("USE_SSE", "1");
    }
    build.compile("imagequant");
    println!("cargo::metadata=include={}", vendor.display());

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set")).join("bindings.rs");
    bindgen::builder()
        .header(header.to_str().expect("non-UTF-8 path"))
        // bindgen's default target is older, and edition 2024 needs 1.85.
        .rust_target(RustTarget::stable(85, 0).expect("supported Rust target"))
        .rust_edition(RustEdition::Edition2024)
        .allowlist_function("liq_.*")
        .allowlist_type("liq_.*")
        .allowlist_var("LIQ_.*")
        // C enums as integer constants: an unexpected value from C must not be UB.
        .default_enum_style(EnumVariation::ModuleConsts)
        // clang's own `stddef.h` (all the header includes), instead of the host libc's, which isn't
        // there when cross-compiling.
        .clang_arg("-ffreestanding")
        // clang's wasm targets default to hidden visibility, and bindgen skips hidden functions.
        .clang_arg("-fvisibility=default")
        .generate()
        .expect("generating libimagequant bindings (needs libclang)")
        .write_to_file(out)
        .expect("writing libimagequant bindings");
}
