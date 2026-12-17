# Differences from sharp

`@next/safe-image-optimization` has a chainable API inspired by [sharp](https://sharp.pixelplumbing.com/) to make switching straightforward, but the two libraries have different goals:

- **sharp** (built on libvips) is a fast, general-purpose image processing library with a broad feature set and wide format support.
- **`@next/safe-image-optimization`** is built specifically for Next.js's image optimizer (`next/image`). It supports only the operations Next.js needs and runs them in isolated workers using memory-safe Rust decoders.

Because of these different goals, `@next/safe-image-optimization` is not a drop-in replacement for sharp.

## API and pipeline

- **Pools instead of a default function:** Pipelines are created with `defaultPool().prepare(input)` or `pool.prepare(input)` instead of calling `sharp(input, options)`.
- **Concurrency:** The pool's `maxWorkers` option sets how many images are processed in parallel (default: `os.availableParallelism()`). In sharp, that's the size of libuv's thread pool (`UV_THREADPOOL_SIZE`, 4 by default), which has no effect on this library. There's no equivalent of `sharp.concurrency()`, which sets how many threads libvips uses for a single image: each image is processed by one single-threaded worker.
- **Limits:** Instead of constructor options (like sharp's `limitInputPixels`), per-image limits are chained methods (`.limitInputPixels()`, `.limitOutputBytes()`, `.allowInputFormats()`, `.animated()`, `.timeoutMs()`, `.decodeTimeoutMs()`, and `.cpuTimeoutMs()`). The memory limit is a pool option (`new Pool({ limitMemoryBytes })`), since it applies to each worker.
- **Cancellation and shutdown:** `toBuffer()` and `metadata()` accept an `AbortSignal` (`{ signal }`), and pools can be shut down with `close()` or `destroy()`.
- **In-memory input only:** Input must be a `Buffer`, `Uint8Array` (or another `ArrayBufferView`), `ArrayBuffer`, or `SharedArrayBuffer`. File paths and streams are not supported.
- **Strict option validation:** Unsupported or unknown options (such as `fit` or `progressive`) are rejected with a `TypeError` instead of being ignored. Most options are validated in the worker when `toBuffer()` or `metadata()` is called, so invalid options reject the returned promise rather than throwing synchronously.
- **Timeouts:** Set timeouts in milliseconds with `timeoutMs(ms)` instead of sharp's `timeout({ seconds })`. `decodeTimeoutMs(ms)` adds a separate timeout for decoding, and `cpuTimeoutMs(ms)` adds a CPU time limit (`RLIMIT_CPU`), which sharp doesn't have. Unlike sharp, there are default timeouts: 7 seconds for `timeoutMs()` and `cpuTimeoutMs()`, and half that for `decodeTimeoutMs()`.
- **Errors:** Processing failures reject with a `SafeImageOptimizationError` that has a stable `code` property (such as `ERR_UNSUPPORTED_INPUT_FORMAT`, `ERR_LIMIT_EXCEEDED_MEMORY`, or `ERR_TIMEOUT`). Invalid options are `TypeError`s with the code `ERR_INVALID_OPTIONS`.
- **`limitInputPixels`:** Applies to `metadata()` and to the target render size of SVGs, in addition to raster decoding. Like sharp, it does not apply to raster images embedded inside an SVG.
- **Removing limits:** `0` removes any limit or timeout, like sharp's `limitInputPixels: 0` and `timeout({ seconds: 0 })`. `limitInputPixels` doesn't accept sharp's `false` (no limit) or `true` (the default).

## Operations

- **Resizing:** `resize()` only takes a single options object (`resize({ width, height })`), not sharp's positional `resize(width, height, options)` form. It always behaves like sharp's default `fit: 'cover'` with centered cropping (`position: 'centre'`). Other `fit` modes, crop positions, and background colors are not supported. Supported resampling `kernel` values are `nearest`, `linear`, `cubic`, and `lanczos3`. Because resizing uses the `fast_image_resize` crate rather than libvips, output pixels differ slightly and resizing is slower.
- **Rotation:** `rotate(angle)` only supports multiples of 90°. Unlike sharp, `rotate()` without an angle throws a `TypeError` instead of auto-orienting; use `autoOrient()`, which always runs before `rotate(angle)`.
- **Other operations:** Operations that Next.js does not use—such as `extract`, `flip`, `flop`, `blur`, `sharpen`, `composite`, `flatten`, and `trim`—are not included.

## Formats

- **Output format is required:** `toBuffer()` rejects with `ERR_INVALID_OPTIONS` unless an output format method (`jpeg()`, `png()`, `webp()`, `gif()`, or `avif()`) was called. sharp defaults to the input format. In TypeScript, a missing or second output format is also a type error (with or without `strict`), so use the pipeline that the format method returns.
- **Unsupported formats:** HEIF input is not supported. HEIF and TIFF output are not supported.
- **AVIF output:** Requires `libavif` (built with `libaom`) installed on the system, unlike sharp, which bundles `libheif` and `libaom` (see [AVIF output](avif.md)). Supports `quality` (default `50`), `lossless` (`false`), `effort` (`4`), and `chromaSubsampling` (`'4:4:4'`), but not `bitdepth` (always 8-bit) or `tune`. Output is tagged as sRGB via CICP (`nclx`) rather than an ICC profile.
- **Animated images:** Only the first frame of animated GIF, WebP, APNG, and AVIF images is decoded (`animated('first-frame')`, the default), and animated output is not supported. `animated('reject')` rejects animated inputs with `ERR_ANIMATED` before decoding.
- **AVIF input:** Grid (tiled) AVIFs and AVIF image sequences are rejected. Orientation (`irot`, `imir`) and cropping (`clap`) properties in the AVIF container are ignored.
- **SVG input:** SVG is rejected unless allowed explicitly with `allowInputFormats()`, because the pixel limit doesn't apply to raster images embedded in an SVG. SVGs are rendered with `resvg` instead of `librsvg`. Text elements are not rendered (no fonts are bundled; Next.js Open Graph images convert text to paths with Satori), `<image>` elements only load `data:` URLs, and compressed `.svgz` files are not supported.
- **TIFF input:** YCbCr TIFFs (which includes most JPEG-compressed TIFFs) are not supported.
- **JPEG output:** Encodes baseline JPEGs with the pure-Rust `jpeg-encoder` crate by default, which produces somewhat larger files than sharp. Passing `mozjpeg: true` uses mozjpeg with the same preset as sharp (including progressive encoding), though it is compiled without assembly optimizations and is slower than in sharp. Individual options like `progressive`, `chromaSubsampling` (always 4:2:0), `optimiseCoding` (always enabled), and `quantisationTable` are not configurable.
- **PNG output:** Always produces lossless truecolor PNGs. Palette quantization (`palette` / `quality`) is not supported, and `adaptiveFiltering` defaults to `true` (sharp defaults to `false`).

## Performance

`@next/safe-image-optimization` is slower than sharp, and the gap depends on the image. Four things account for most of it:

- **A worker process per image.** By default a worker handles one image and is then replaced, so every image pays for starting a worker (~0.5 ms on Linux with the fork server) and for copying the input and output through a pipe. `replaceWorkerAfter` trades that isolation for throughput.
- **Less shrink-on-load.** Like libvips, this library decodes a JPEG at a reduced DCT scale when the result is about to be shrunk, using zune-jpeg's reduced IDCT, at 1/4 (from a 5x shrink) and 1/8 (from 9x). Unlike sharp, it never decodes at 1/2: zune-jpeg's reduced IDCTs are scalar, while libjpeg-turbo's have SIMD, and at 1/2 decoding and resizing a 3000x2000 JPEG took about 10% longer than at full size with zune-jpeg's SIMD IDCT. So between 3x and 5x, it decodes the full image where sharp decodes a quarter of the pixels.
- **One thread per image.** libvips splits a single image across several threads, and this library doesn't, so the gap is widest when only one image is being processed at a time. Throughput here comes from processing several images at once, in separate workers.
- **Resizing and encoding in Rust.** Resampling uses the `fast_image_resize` crate rather than libvips, and JPEG uses `jpeg-encoder` (or mozjpeg without assembly) rather than libjpeg-turbo.

[`packages/bench`](../packages/bench/README.md) measures all of this against sharp, `@napi-rs/image`, and `Bun.Image`, and documents what the numbers don't cover.

## Colors, metadata, and platforms

- **Metadata:** All metadata (such as EXIF, XMP, and IPTC) is stripped from output images. `metadata()` returns a smaller set of fields: `format`, `width`, `height`, `hasAlpha`, `orientation`, `hasProfile`, and `autoOrient`.
- **Colors:** Output is always untagged 8-bit sRGB, and sharp's color configuration methods (`keepIccProfile()`, `withIccProfile()`, `withMetadata()`, `toColourspace()`, `pipelineColourspace()`, `gamma()`, `keepGainMap()`, `withGainMap()`) are not supported. See [Color handling](colors.md) for details on ICC profiles, bit depth, CICP, CMYK, and HDR, including a comparison with sharp's default color behavior.
- **Platforms:** See [Platform support](platforms.md) for supported operating systems and CPU architectures compared to sharp.
