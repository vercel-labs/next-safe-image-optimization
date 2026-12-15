//! Generates `$OUT_DIR/bindings.rs` from libavif 1.0.0's header (`include/avif/avif.h`, copied by
//! `scripts/update-libavif-header.mjs`).

use std::{env, path::PathBuf};

use bindgen::{EnumVariation, RustEdition, RustTarget};

const HEADER: &str = "include/avif/avif.h";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={HEADER}");
    // How clang-sys finds libclang. A different libclang can generate different bindings.
    for var in ["LIBCLANG_PATH", "LLVM_CONFIG_PATH", "CLANG_PATH"] {
        println!("cargo::rerun-if-env-changed={var}");
    }

    // The crate is empty without a dynamic loader (wasm), so don't require libclang there.
    let family = env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();
    if !family.split(',').any(|f| f == "unix" || f == "windows") {
        return;
    }

    let builder = bindgen::builder()
        .header(HEADER)
        // bindgen's default target is older, and edition 2024 needs 1.85.
        .rust_target(RustTarget::stable(85, 0).expect("supported Rust target"))
        .rust_edition(RustEdition::Edition2024)
        // Function pointers in a struct, which `LibAvif::from_library` loads. Without
        // `require-all`, a missing function would only fail when it's called.
        .dynamic_library_name("LibAvif")
        .dynamic_link_require_all(true)
        // Constants, not Rust enums: a newer libavif can return values that 1.0 doesn't have, which
        // would be undefined behavior in a Rust enum.
        .default_enum_style(EnumVariation::Consts)
        .prepend_enum_name(false)
        // bindgen generates for cargo's `TARGET`, so the layout checks are the target's. Enums' types
        // differ between targets (signed on MSVC, unsigned elsewhere).
        //
        // clang's own `stdint.h` and `stddef.h` (all the header includes), instead of the host
        // libc's, which aren't there when cross-compiling.
        .clang_arg("-ffreestanding")
        // Everything that `avif.h` declares (but not the clang headers' types). Unused constants and
        // types cost nothing. Every function is a `LibAvif` field that `from_library` resolves,
        // which is fine: libavif exports every function in its header, unconditionally.
        .allowlist_file(".*[/\\\\]avif\\.h");

    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set")).join("bindings.rs");
    builder
        .generate()
        .expect("generating libavif bindings (needs libclang)")
        .write_to_file(out)
        .expect("writing libavif bindings");
}
