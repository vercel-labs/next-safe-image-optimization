# Benchmark

Throughput of `@next/safe-image-optimization` against [sharp](https://sharp.pixelplumbing.com/), [`@napi-rs/image`](https://github.com/Brooooooklyn/Image), and [`Bun.Image`](https://bun.com/docs/runtime/image), on the pipeline Next.js's image optimizer runs: auto-orient with EXIF, resize to a width, encode.

The method comes from [`@napi-rs/image`'s benchmark](https://github.com/Brooooooklyn/Image/blob/main/bench/bench.mjs), which compares itself to sharp on the same pipeline: submit one image repeatedly, with a fixed number in flight at once, and report completed images per second. Two things differ:

- Every image that starts is waited for and counted, and the rate is measured against the average time a slot spent working, rather than against the wall time of the whole run. Otherwise the tail where slots finish their last image, and the machine is only partly busy, counts against the result.
- The input images are generated with sharp at startup, instead of being read from the repository, because this repository doesn't commit images (the tests generate their fixtures the same way). They're fractal (1/f) value noise, which has roughly the frequency content of a photograph, and a fixed seed, so every machine benchmarks the same bytes.

## Running it

```sh
pnpm bench:release        # from the repository root, or from this directory
pnpm bench:bun:release    # the same, under Bun, which adds the Bun.Image entry
```

That builds the release worker and the JS package first, then runs every input and output format, which takes a few minutes. `pnpm bench` and `pnpm bench:bun` use the debug worker, which is much slower and not worth measuring.

Options, from this directory (from the root, turbo needs them after a separator: `pnpm bench:release -- --formats webp`):

```sh
pnpm bench:release --help
pnpm bench:release --inputs small --formats webp          # one suite
pnpm bench:release --libraries sharp,safe-image           # two of the entries
pnpm bench:release --concurrency 8 --duration 30          # longer, with more in flight
pnpm bench:release --json > results.json
```

### Running under Bun

`Bun.Image` ships with [Bun](https://bun.com) (1.4 and later) rather than as a package, so the only way to measure it is to run the benchmark itself under Bun, which `pnpm bench:bun:release` does. Bun runs the same files unchanged — including the worker pool, which talks to its workers over the same IPC channel Node.js uses — and `libraries.ts` adds the `Bun.Image` entry only when `Bun.Image` exists, so a Node.js run measures exactly what it measured before.

**Only compare rows within one run.** Every entry is measured under whichever runtime started the benchmark, and the two runtimes don't give the same library the same number: they run different JavaScript engines, and they schedule native work on different thread pools. The results below have a table per runtime for that reason.

### Threads

sharp and `@napi-rs/image` run each image on libuv's thread pool, which has 4 threads by default, so under Node.js on a machine with more cores than that, raise `UV_THREADPOOL_SIZE` before deciding anything. It does nothing for `@next/safe-image-optimization`, which uses worker processes, and nothing at all under Bun, which doesn't use libuv: `UV_THREADPOOL_SIZE=1` cuts `@napi-rs/image` to about a quarter of its throughput under Node.js and leaves it unchanged under Bun.

### Instruction counts

Throughput depends on the machine, and on whatever else is running on it, so it can't tell a pull request's slowdown from a noisy CI runner. `instructions.ts` instead counts the CPU instructions `@next/safe-image-optimization` executes for each of the same pipelines (both inputs, to WebP and JPEG), with Valgrind's cachegrind, which gives almost the same number on every run. It runs [`crates/core/examples/instructions.rs`](../../crates/core/examples/instructions.rs), which handles one request with `nsio_core::protocol::handle`, without the worker's process setup and seccomp filters, which Valgrind can't run under. On Linux, with Valgrind installed:

```sh
cargo build --release --locked --example instructions -p nsio-core
pnpm instructions                                        # from this directory
pnpm instructions --base <harness> --head <harness>      # compare two builds
pnpm instructions --base <harness> --max-increase 2      # exit with 1 above a 2% increase
```

CI runs it on every pull request (the `Benchmark instruction count` job), against a build of the pull request's base with the same harness, and writes the counts for both, the difference, and the percent change to the job summary. It fails if any case grows by more than 3%, unless the pull request has the `skip-benchmark` label (the job reads the current labels, so add it and re-run the job). Only people with triage access can add labels, so contributors can't skip it themselves.

An instruction count measures work, not time: it doesn't see cache misses, branch mispredictions, or that some instructions are slower than others, nor the cost of starting and replacing workers. Valgrind's simulated CPU may not report every extension the real one has (like AVX-512), so SIMD code can take different paths than it would natively, though the same ones for both builds. The count includes starting the process and reading the request, which are the same for every build.

## What it measures

| Entry                                                    | Notes                                                                                                                 |
| -------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `sharp`                                                  | `sharp(input).rotate().resize(width).<format>({ quality }).toBuffer()`                                                |
| `@napi-rs/image`                                         | `new Transformer(input).rotate().resize(width).<format>(quality)`                                                     |
| `Bun.Image`                                              | `new Bun.Image(input).resize(width).<format>({ quality }).bytes()`, under Bun only                                    |
| `@next/safe-image-optimization`                          | Default pool: one image per worker process, then the worker is replaced                                               |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` | The same, with workers reused for 64 images — the throughput cost of replacing them is the gap between these two rows |

`Bun.Image` has no call for auto-orienting, because `autoOrient` is its constructor's default and applies the EXIF orientation before everything else, and its `resize(width)` keeps the aspect ratio like sharp's. On the small input its output has the same dimensions as sharp's and its pixels are within about 2/255 per channel; on the large one it rounds the height down to 426 where sharp rounds it up to 427.

Inputs are a 600x450 JPEG with EXIF orientation 5 resized to 225px (the size and pipeline `@napi-rs/image`'s benchmark uses), a 3000x2000 JPEG resized to 640px (closer to a photo someone would upload), and the same 3000x2000 JPEG resized to a 256px thumbnail (which sharp and `@next/safe-image-optimization` decode at 1/8). Output formats are WebP (quality 75), JPEG (quality 75), and AVIF (quality 70, 4:2:0).

Two entries can be missing from the AVIF suites. `@next/safe-image-optimization` encodes AVIF with the system's libavif (built with libaom, see [AVIF output](../../docs/avif.md)), so `libraries.ts` asks the pool's `outputFormats()` at startup and only adds its AVIF cells where the workers can load it. `Bun.Image` encodes JPEG, PNG, and WebP with codecs linked into every build, but goes to the operating system for AVIF, which Linux has no encoder for and macOS only has on Apple Silicon M3+; `libraries.ts` finds out by encoding an 8x8 image at startup, so the row appears on a machine that can.

## What the numbers don't say

Each library runs with its own defaults, because that's what a caller gets. The defaults are not equivalent:

- **Different encoders.** sharp's and `Bun.Image`'s JPEG encoder is libjpeg-turbo, `@napi-rs/image`'s is mozjpeg, and this library's default is the pure-Rust `jpeg-encoder` (mozjpeg, without assembly, behind `mozjpeg: true`). The AVIF encoders differ too. Equal `quality` numbers are not equal visual quality, and the output sizes in the table differ by much more than the quality setting suggests.
- **Different amounts of work.** libvips, `Bun.Image`, and `@next/safe-image-optimization` all decode a JPEG at a reduced DCT scale when the result is going to be shrunk (shrink-on-load), while `@napi-rs/image` always decodes at full size. sharp and `@next/safe-image-optimization` use the same factors (1/2 for the large input, 1/8 for the thumbnail), though zune-jpeg's reduced IDCTs are scalar while libjpeg-turbo's have SIMD. `Bun.Image` reduces whenever the target is at most half the source. That's a real advantage, not a measurement artifact, but it's an advantage at one specific step.
- **Different metadata.** `Bun.Image` copies the input's ICC profile into its output; sharp, `@napi-rs/image`, and this library all drop it. That's about 0.5 kB of every output size `Bun.Image` reports, so the `output` column isn't quite comparable either.
- **Different ways of using the cores.** libvips splits a single image across its own threads (`VIPS_CONCURRENCY`, which defaults to the core count), so several images in flight on a small machine oversubscribe the CPU. `@next/safe-image-optimization` processes each image in one single-threaded worker, so its throughput comes entirely from running several at once. Run `--concurrency 1` as well as the default to see both ends of that; the results below include it.
- **Different isolation.** This library pays for a worker process per image (and for copying the image in and out of it) in exchange for keeping a decoder bug out of the Node.js process. sharp, `@napi-rs/image`, and `Bun.Image` all decode in the same process, so an input that reaches a bug in one of them reaches the whole application. The two `@next/safe-image-optimization` rows bracket what avoiding that costs.
- **One machine, one image.** Throughput depends on the input's content and size, the output size, core count, and how much concurrency the caller actually has. Measure your own workload before choosing.

## Results

One run per runtime, back to back on the same freshly started 4 vCPU x86-64 Vercel Sandbox (Intel Xeon @ 2.90GHz, 8 GB, Ubuntu 26.04), with the default 4 images in flight, `UV_THREADPOOL_SIZE` unset, sharp 0.35.5 (libvips 8.18.7), and `@napi-rs/image` 1.16.0. `@next/safe-image-optimization` is a release worker built from this repository (0.0.5, with JPEG shrink-on-load), with Ubuntu's `libavif16` (libavif 1.3.0, aom 3.13.1) for AVIF.

This is a shared cloud VM, and each cell is a single 10-second measurement (5 seconds for latency). sharp, whose code is the same in both runs, moved by up to 8% between them, so treat smaller differences as noise, and rerun on your own hardware.

### Node.js

Node.js v24.24.0. Completed images per second, with 4 in flight at once.

**600x450 JPEG, EXIF orientation 5 → 225px** (the input and pipeline `@napi-rs/image`'s benchmark uses)

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |      167 |      265 |     14.7 |
| `@napi-rs/image`                                         |      248 |      357 |     26.7 |
| `@next/safe-image-optimization`                          |      314 |      605 |     26.6 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      385 |      931 |     27.4 |

**3000x2000 JPEG → 640px**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     58.0 |     90.9 |      4.7 |
| `@napi-rs/image`                                         |     26.1 |     28.6 |      8.2 |
| `@next/safe-image-optimization`                          |     70.8 |      109 |     10.3 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |     80.5 |      124 |     10.7 |

**3000x2000 JPEG → 256px thumbnail**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |      176 |      230 |     21.3 |
| `@napi-rs/image`                                         |     28.4 |     29.2 |     17.2 |
| `@next/safe-image-optimization`                          |      221 |      264 |     36.7 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      249 |      306 |     39.3 |

And the same pipelines with only one image at a time, as latency per image in milliseconds:

| Library                                                  | small WebP | small JPEG | large WebP | large JPEG | thumbnail WebP | thumbnail JPEG |
| -------------------------------------------------------- | ---------: | ---------: | ---------: | ---------: | -------------: | -------------: |
| sharp                                                    |       17.5 |       11.2 |       68.1 |       41.9 |           19.0 |           15.0 |
| `@napi-rs/image`                                         |       15.4 |       11.6 |      160.9 |      142.9 |          144.0 |          161.3 |
| `@next/safe-image-optimization`                          |       10.8 |        5.1 |       53.1 |       35.8 |           17.4 |           14.5 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |        9.0 |        3.9 |       49.2 |       32.8 |           15.5 |           12.2 |

### Bun

Bun 1.4.5. This is the only run with a `Bun.Image` row, and because the machine is Linux, it has no AVIF encoder.

Completed images per second, with 4 in flight at once:

**600x450 JPEG, EXIF orientation 5 → 225px** (the input and pipeline `@napi-rs/image`'s benchmark uses)

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |      181 |      287 |     15.0 |
| `@napi-rs/image`                                         |      264 |      358 |     26.6 |
| `Bun.Image`                                              |      573 |     3018 |        — |
| `@next/safe-image-optimization`                          |      331 |      657 |     25.8 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      426 |      919 |     27.6 |

**3000x2000 JPEG → 640px**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     58.1 |     86.0 |      4.6 |
| `@napi-rs/image`                                         |     26.2 |     29.3 |      8.0 |
| `Bun.Image`                                              |      112 |      243 |        — |
| `@next/safe-image-optimization`                          |     72.4 |      101 |     10.0 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |     79.9 |      119 |     10.5 |

**3000x2000 JPEG → 256px thumbnail**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |      176 |      226 |     21.4 |
| `@napi-rs/image`                                         |     28.9 |     30.1 |     17.0 |
| `Bun.Image`                                              |      280 |      377 |        — |
| `@next/safe-image-optimization`                          |      212 |      268 |     36.0 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      249 |      312 |     38.9 |

And with only one image at a time, as latency per image in milliseconds:

| Library                                                  | small WebP | small JPEG | large WebP | large JPEG | thumbnail WebP | thumbnail JPEG |
| -------------------------------------------------------- | ---------: | ---------: | ---------: | ---------: | -------------: | -------------: |
| sharp                                                    |       17.8 |       11.4 |       67.7 |       40.0 |           22.0 |           15.0 |
| `@napi-rs/image`                                         |       17.2 |       12.6 |      154.9 |      138.2 |          160.8 |          141.9 |
| `Bun.Image`                                              |        7.1 |        1.2 |       37.0 |       16.4 |           15.4 |           11.3 |
| `@next/safe-image-optimization`                          |       10.9 |        5.4 |       57.3 |       36.8 |           18.4 |           14.1 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |        9.2 |        3.8 |       49.6 |       33.1 |           17.8 |           13.0 |

What stands out:

- **`@next/safe-image-optimization` is the fastest of the four Node.js entries in every suite, even replacing a worker after every image.** It's 1.9x (WebP) and 2.3x (JPEG) sharp's throughput on the small input, 1.2x on the large one, and 1.14-1.26x on the thumbnail, and 1.3-1.7x `@napi-rs/image`'s on the small input. With one image at a time, it's also faster than sharp in all six pipelines, though only by 0.5-1.6 ms on the thumbnail.
- **Shrink-on-load is most of the gap on large inputs.** `@napi-rs/image` always decodes the full 6 megapixels, so it manages 26-29 images per second on both the 640px and 256px outputs. `@next/safe-image-optimization` decodes the same JPEG at 1/2 and 1/8 (sharp's factors), and is 2.7-3.8x faster on the large input and 7.8-9.0x on the thumbnail. Its reduced IDCT is still scalar (see [future work](../../docs/future-work.md)), so sharp gains more from it than this library does.
- **Replacing a worker after every image costs 18-35% of WebP and JPEG throughput on the small input** (the gap between the two `@next/safe-image-optimization` rows; 22-29% in the Bun run), 9-15% on the larger ones, and 3-8% for AVIF, where encoding dominates. With one image at a time it's about 1-4 ms of extra latency per image (once 7.7 ms, in the Bun run), a fixed cost that matters less the larger the image.
- **AVIF is now comparable.** With libavif and libaom, `@next/safe-image-optimization` matches `@napi-rs/image` on the small input (26.6 against 26.7 images per second), and is faster than every other entry on the large input and the thumbnail (10.3 and 36.7, against sharp's 4.7 and 21.3). AVIF is still the slowest output by far: about 11-12x slower than WebP on the small input, for every library.
- **`Bun.Image` is the fastest entry in every WebP and JPEG suite** — 1.3-1.7x `@next/safe-image-optimization` for WebP, 1.4x for the JPEG thumbnail, 2.4x for the large JPEG, and 4.6x for the small JPEG, where its fixed per-image cost (1.2 ms an image with one in flight) is lowest. It decodes with libjpeg-turbo's SIMD shrink-on-load, encodes with the same libjpeg-turbo and libwebp as sharp, and does very little around them. It also decodes in the application's own process, which is what `@next/safe-image-optimization` gives up throughput to avoid.
- **Quality numbers are not comparable across encoders.** At `quality: 70`, sharp produced a 22.2 kB AVIF from the large input, against 13.0 kB for `@napi-rs/image` and 13.1 kB for this library, and at `quality: 75`, `@napi-rs/image`'s mozjpeg produced 39.1 kB against 24.0 kB for sharp and 23.9 kB for this library. Encoding speed and file size trade against each other, so the slower encoder in a row may simply be doing more.
