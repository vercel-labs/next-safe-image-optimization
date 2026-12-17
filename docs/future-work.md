# Future work

Possible future improvements:

- **Additional formats and encoding features:**
  - Bundled AVIF output encoding (it currently needs the system's libavif)
  - PNG palette quantization for smaller files
  - Sandboxed decoders (compiled to C with `wasm2c`) for formats without good permissively-licensed Rust alternatives such as HEIF
- **Performance:** Decoding a JPEG at a reduced DCT scale for smaller shrinks too. JPEGs that shrink by 8x or more are decoded at 1/4 or 1/8 (`crates/core/src/decode/jpeg.rs`), but zune-jpeg's reduced IDCTs are scalar, so 1/2 to 7/8 are slower than a full-size decode and resize. libvips (and `Bun.Image`) also decode at 1/2, which is most of sharp's advantage when resizing a large JPEG by 2-8x — see [`packages/bench`](../packages/bench/README.md).
- **Animated output:** A new `animated()` mode (alongside `'first-frame'` and `'reject'`) that transforms every frame of an animated image when the output format supports animation (such as GIF or WebP), rather than only decoding the first frame.
