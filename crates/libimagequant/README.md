# nsio-libimagequant

Rust bindings to the BSD-2-Clause licensed fork of `libimagequant` 2.4.1 ([lovell/libimagequant](https://github.com/lovell/libimagequant)), which converts RGBA images to 8-bit palettes with alpha.

> **Note:** If you do not need a BSD-licensed implementation, consider using [`imagequant`](https://crates.io/crates/imagequant) instead — it is a better-maintained alternative written in Rust.

## Crates

- `nsio-libimagequant` — Safe, high-level Rust API (MIT, like the rest of this repository).
- `nsio-libimagequant-sys` — Raw FFI bindings statically linked against the vendored C sources (`vendor/libimagequant`, a git submodule), under libimagequant's license (BSD-2-Clause). `build.rs` generates the bindings with bindgen, so building needs libclang and clang's own headers (like `stddef.h`). Set `LIBCLANG_PATH` if bindgen can't find libclang.

## Usage

```rust
use nsio_libimagequant::{Attributes, Image, Rgba};

let (width, height) = (64, 64);
let pixels: Vec<Rgba> = (0..width * height)
    .map(|i| Rgba::new((i % width * 4) as u8, (i / width * 4) as u8, 128, 255))
    .collect();

let mut attr = Attributes::new();
attr.set_max_colors(16)?;

let mut image = Image::new(&attr, &pixels, width, height, 0.0)?;
let mut result = attr.quantize(&mut image)?;
let (palette, indexes) = result.remap(&mut image)?;
```

Anything that links these crates must also link `nsio-alloc` (`use nsio_alloc as _;`), which defines the allocator that `.cargo/config.toml` compiles libimagequant to use.
