# nsio-libavif-sys

Bindings to libavif 1.x (soname 16), loaded dynamically at runtime rather than linked at build time. `build.rs` generates them with [bindgen](https://github.com/rust-lang/rust-bindgen) from libavif 1.0.0's `avif.h`, which is committed (`include/avif/avif.h`), so building needs libclang and clang's own headers (like `stdint.h`), but not libavif. Installing clang provides both: Debian's `libclang1-<version>` package alone doesn't have the headers. Set `LIBCLANG_PATH` if bindgen can't find libclang.

## Changing the bindings

- **Every function, type, and constant** in `avif.h` is generated (`build.rs` allowlists the file, not individual items), so using another one needs no changes here. `LibAvif::from_library` resolves every function, which libavif always exports.
- **To change the pinned commit** (`LIBAVIF_COMMIT` in `scripts/update-libavif-header.mjs`), run `pnpm update:libavif-header`, which fetches `avif.h` and `LICENSE` from libavif's repository into a temporary directory, and copies the header and the portion of `LICENSE` covering it here. Never pin a release newer than the oldest one the worker supports. The bindings come from the oldest soname 16 release, so referencing a field or function added in a later release causes a compile error instead of a runtime crash against an older library.

bindgen generates for the build's target (cargo's `TARGET`), with clang's own `stdint.h` and `stddef.h` instead of the target libc's, so cross-compiling needs no sysroot. The output mostly doesn't depend on the target, except for enums' types: signed on MSVC, unsigned elsewhere. On wasm, where the crate is empty, it generates nothing, so libclang isn't needed.
