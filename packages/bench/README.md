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
- **Different amounts of work.** libvips, `Bun.Image`, and `@next/safe-image-optimization` all decode a JPEG at a reduced DCT scale when the result is going to be shrunk (shrink-on-load), while `@napi-rs/image` always decodes at full size. Both sharp and `@next/safe-image-optimization` decode the thumbnail input at 1/8, but only sharp decodes the large input at 1/2: zune-jpeg's reduced IDCTs are scalar while libjpeg-turbo's have SIMD, and at 1/2 that's slower than zune-jpeg's full-size decode. `Bun.Image` reduces whenever the target is at most half the source. That's a real advantage, not a measurement artifact, but it's an advantage at one specific step.
- **Different metadata.** `Bun.Image` copies the input's ICC profile into its output; sharp, `@napi-rs/image`, and this library all drop it. That's about 0.5 kB of every output size `Bun.Image` reports, so the `output` column isn't quite comparable either.
- **Different ways of using the cores.** libvips splits a single image across its own threads (`VIPS_CONCURRENCY`, which defaults to the core count), so several images in flight on a small machine oversubscribe the CPU. `@next/safe-image-optimization` processes each image in one single-threaded worker, so its throughput comes entirely from running several at once. Run `--concurrency 1` as well as the default to see both ends of that; the results below include it.
- **Different isolation.** This library pays for a worker process per image (and for copying the image in and out of it) in exchange for keeping a decoder bug out of the Node.js process. sharp, `@napi-rs/image`, and `Bun.Image` all decode in the same process, so an input that reaches a bug in one of them reaches the whole application. The two `@next/safe-image-optimization` rows bracket what avoiding that costs.
- **One machine, one image.** Throughput depends on the input's content and size, the output size, core count, and how much concurrency the caller actually has. Measure your own workload before choosing.

## Results

One run per runtime, back to back on the same 4 vCPU x86-64 Vercel Sandbox (Intel Xeon @ 2.50GHz, 8 GB, Ubuntu 26.04), with the default 4 images in flight, `UV_THREADPOOL_SIZE` unset, sharp 0.35.5 (libvips 8.18.7), and `@napi-rs/image` 1.16.0. `@next/safe-image-optimization` is a release worker built from this repository (0.0.5, with JPEG shrink-on-load at 1/4 and 1/8), with Ubuntu's `libavif16` (libavif 1.3.0, aom 3.13.1) for AVIF.

This is a shared cloud VM with noticeable CPU steal, and each cell is a single 10-second measurement (5 seconds for latency). sharp, whose code is the same in both runs, differed by up to a third between them, so compare rows within a table, treat the ratios as approximate, and rerun on your own hardware.

### Node.js

Node.js v24.24.0. Completed images per second, with 4 in flight at once.

**600x450 JPEG, EXIF orientation 5 → 225px** (the input and pipeline `@napi-rs/image`'s benchmark uses)

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     96.5 |      132 |      7.7 |
| `@napi-rs/image`                                         |      158 |      154 |     13.5 |
| `@next/safe-image-optimization`                          |      184 |      319 |     11.3 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      272 |      590 |     12.6 |

**3000x2000 JPEG → 640px**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     31.1 |     51.0 |      2.9 |
| `@napi-rs/image`                                         |     14.9 |     16.1 |      5.1 |
| `@next/safe-image-optimization`                          |     42.6 |     62.5 |      5.9 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |     53.4 |     92.1 |      5.5 |

**3000x2000 JPEG → 256px thumbnail**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     94.2 |      133 |     11.4 |
| `@napi-rs/image`                                         |     19.0 |     19.7 |      9.2 |
| `@next/safe-image-optimization`                          |      118 |      139 |     14.8 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      159 |      164 |     14.6 |

And the same pipelines with only one image at a time, as latency per image in milliseconds:

| Library                                                  | small WebP | small JPEG | large WebP | large JPEG | thumbnail WebP | thumbnail JPEG |
| -------------------------------------------------------- | ---------: | ---------: | ---------: | ---------: | -------------: | -------------: |
| sharp                                                    |       37.1 |       26.0 |      110.1 |       75.5 |           29.1 |           23.2 |
| `@napi-rs/image`                                         |       24.7 |       19.5 |      231.0 |      208.3 |          194.7 |          190.5 |
| `@next/safe-image-optimization`                          |       17.5 |        9.8 |       82.7 |       56.0 |           26.1 |           21.8 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |       14.9 |        6.7 |       65.5 |       41.3 |           23.1 |           19.9 |

### Bun

Bun 1.4.5. This is the only run with a `Bun.Image` row, and because the machine is Linux, it has no AVIF encoder.

Completed images per second, with 4 in flight at once:

**600x450 JPEG, EXIF orientation 5 → 225px** (the input and pipeline `@napi-rs/image`'s benchmark uses)

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |      109 |      146 |     10.0 |
| `@napi-rs/image`                                         |      165 |      251 |     14.9 |
| `Bun.Image`                                              |      429 |     2651 |        — |
| `@next/safe-image-optimization`                          |      221 |      345 |     11.9 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      309 |      634 |     14.3 |

**3000x2000 JPEG → 640px**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     41.5 |     59.5 |      2.9 |
| `@napi-rs/image`                                         |     18.9 |     18.7 |      4.8 |
| `Bun.Image`                                              |     81.7 |      172 |        — |
| `@next/safe-image-optimization`                          |     47.8 |     63.5 |      5.9 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |     59.0 |     89.9 |      4.2 |

**3000x2000 JPEG → 256px thumbnail**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     92.5 |      108 |     12.1 |
| `@napi-rs/image`                                         |     16.1 |     16.8 |      8.2 |
| `Bun.Image`                                              |      163 |      190 |        — |
| `@next/safe-image-optimization`                          |      105 |      135 |     19.0 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      107 |      143 |     18.5 |

And with only one image at a time, as latency per image in milliseconds:

| Library                                                  | small WebP | small JPEG | large WebP | large JPEG | thumbnail WebP | thumbnail JPEG |
| -------------------------------------------------------- | ---------: | ---------: | ---------: | ---------: | -------------: | -------------: |
| sharp                                                    |       33.1 |       21.4 |      102.6 |       69.8 |           32.7 |           26.1 |
| `@napi-rs/image`                                         |       25.5 |       23.2 |      255.7 |      219.3 |          216.9 |          232.9 |
| `Bun.Image`                                              |       10.0 |        1.9 |       61.5 |       27.1 |           22.7 |           16.8 |
| `@next/safe-image-optimization`                          |       17.5 |        9.1 |       96.4 |       66.1 |           30.3 |           24.3 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |       13.3 |        6.2 |       68.4 |       49.9 |           25.1 |           22.1 |

What stands out:

- **`@next/safe-image-optimization` has the highest WebP and JPEG throughput of the four Node.js entries in every suite, even replacing a worker after every image.** Against sharp, it's 1.9x (WebP) and 2.4x (JPEG) on the small input, 1.2-1.4x on the large one, and 1.05-1.25x on the thumbnail. With one image at a time, it's also faster than sharp in all six pipelines, in both runtimes.
- **Shrink-on-load is most of the gap on large inputs.** `@napi-rs/image` always decodes the full 6 megapixels, so its throughput is about the same for the 640px and 256px outputs. `@next/safe-image-optimization` decodes the large input at full size too (sharp would use 1/2), and is still 2.9-3.9x faster than `@napi-rs/image` there. It decodes the thumbnail at 1/8, where it's 6.2-7.1x faster.
- **Replacing a worker after every image costs the most on the small input**: 28-46% of throughput (the gap between the two `@next/safe-image-optimization` rows), and 2-32% on the larger inputs. With one image at a time it's about 2-5 ms of extra latency per image on the small input and the thumbnail, and 15-28 ms on the large input. This is the price of the isolation guarantee, and `replaceWorkerAfter` lets callers trade it away.
- **AVIF works now, but it's the slowest output for every library that has it**, at 3-19 images per second. With libavif and libaom, `@next/safe-image-optimization` is a little behind `@napi-rs/image` on the small input (11.3 against 13.5 images per second), and ahead of both other entries on the large input and the thumbnail (5.9 and 14.8, against sharp's 2.9 and 11.4).
- **`Bun.Image` is the fastest entry in every WebP and JPEG suite**: 1.4-1.9x `@next/safe-image-optimization` on most of them, 2.7x for the large JPEG, and 7.7x for the small JPEG, where its fixed per-image cost (1.9 ms with one in flight) dominates. It decodes with libjpeg-turbo's SIMD shrink-on-load, encodes with the same libjpeg-turbo and libwebp as sharp, and does very little around them. It also decodes in the application's own process, which is what `@next/safe-image-optimization` gives up throughput to avoid.
- **Quality numbers are not comparable across encoders.** At `quality: 70`, sharp produced a 22.2 kB AVIF from the large input, against 13.0 kB for `@napi-rs/image` and 13.1 kB for this library, and at `quality: 75`, `@napi-rs/image`'s mozjpeg produced 39.1 kB against 24.0 kB for both sharp and this library. Encoding speed and file size trade against each other, so the slower encoder in a row may simply be doing more.
