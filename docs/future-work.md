# Future work

Possible future improvements:

- **Additional formats and encoding features:**
  - Bundled AVIF output encoding (it currently needs the system's libavif)
  - PNG palette quantization for smaller files
  - Sandboxed decoders (compiled to C with `wasm2c`) for formats without good permissively-licensed Rust alternatives such as HEIF
- **Performance:** SIMD for zune-jpeg's reduced IDCTs. JPEGs are decoded at 1/4 or 1/8 when they shrink by 5x or more (`crates/core/src/decode/jpeg.rs`), but not at 1/2 like sharp, because zune-jpeg's scalar 4x4 IDCT is about 10% slower than its SIMD full-size one. A vectorized 4x4 kernel upstream would let 3-5x shrinks decode at 1/2 — see [`packages/bench`](../packages/bench/README.md).
- **Animated output:** A new `animated()` mode (alongside `'first-frame'` and `'reject'`) that transforms every frame of an animated image when the output format supports animation (such as GIF or WebP), rather than only decoding the first frame.
