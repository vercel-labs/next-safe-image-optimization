# Future work

Possible future improvements:

- **Additional formats and encoding features:**
  - Bundled AVIF output encoding (it currently needs the system's libavif)
  - PNG palette quantization for smaller files
  - Sandboxed decoders (compiled to C with `wasm2c`) for formats without good permissively-licensed Rust alternatives such as HEIF
- **Performance:** SIMD for zune-jpeg's reduced IDCTs. JPEGs are decoded at a reduced DCT scale with sharp's shrink-on-load factors (`crates/core/src/decode/jpeg.rs`), but zune-jpeg's reduced IDCTs are scalar, so decoding at 1/2 is about 10% slower than a full-size decode with SIMD (1/4 and 1/8 are faster) — see [`packages/bench`](../packages/bench/README.md).
- **Animated output:** A new `animated()` mode (alongside `'first-frame'` and `'reject'`) that transforms every frame of an animated image when the output format supports animation (such as GIF or WebP), rather than only decoding the first frame.
