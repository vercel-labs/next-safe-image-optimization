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

Inputs are a 600x450 JPEG with EXIF orientation 5 resized to 225px (the size and pipeline `@napi-rs/image`'s benchmark uses), and a 3000x2000 JPEG resized to 640px (closer to a photo someone would upload). Output formats are WebP (quality 75), JPEG (quality 75), and AVIF (quality 70, 4:2:0).

Two entries can be missing from the AVIF suites. `@next/safe-image-optimization` has no AVIF encoder at all. `Bun.Image` encodes JPEG, PNG, and WebP with codecs linked into every build, but goes to the operating system for AVIF, which Linux has no encoder for and macOS only has on Apple Silicon M3+; `libraries.ts` finds out by encoding an 8x8 image at startup, so the row appears on a machine that can.

## What the numbers don't say

Each library runs with its own defaults, because that's what a caller gets. The defaults are not equivalent:

- **Different encoders.** sharp's and `Bun.Image`'s JPEG encoder is libjpeg-turbo, `@napi-rs/image`'s is mozjpeg, and this library's default is the pure-Rust `jpeg-encoder` (mozjpeg, without assembly, behind `mozjpeg: true`). The AVIF encoders differ too. Equal `quality` numbers are not equal visual quality, and the output sizes in the table differ by much more than the quality setting suggests.
- **Different amounts of work.** libvips and this library decode a JPEG at a reduced DCT scale when the result is going to be shrunk enough (shrink-on-load, with the same factors), and `Bun.Image` does the same whenever the target is at most half the source, so they decode far fewer pixels than `@napi-rs/image` on the large input. That's a real advantage, not a measurement artifact, but it's an advantage at one specific step.
- **Different metadata.** `Bun.Image` copies the input's ICC profile into its output; sharp, `@napi-rs/image`, and this library all drop it. That's about 0.5 kB of every output size `Bun.Image` reports, so the `output` column isn't quite comparable either.
- **Different ways of using the cores.** libvips splits a single image across its own threads (`VIPS_CONCURRENCY`, which defaults to the core count), so several images in flight on a small machine oversubscribe the CPU. `@next/safe-image-optimization` processes each image in one single-threaded worker, so its throughput comes entirely from running several at once. Run `--concurrency 1` as well as the default to see both ends of that; the results below include it.
- **Different isolation.** This library pays for a worker process per image (and for copying the image in and out of it) in exchange for keeping a decoder bug out of the Node.js process. sharp, `@napi-rs/image`, and `Bun.Image` all decode in the same process, so an input that reaches a bug in one of them reaches the whole application. The two `@next/safe-image-optimization` rows bracket what avoiding that costs.
- **One machine, one image.** Throughput depends on the input's content and size, the output size, core count, and how much concurrency the caller actually has. Measure your own workload before choosing.

## Results

One run per runtime, on shared cloud VMs, with 4 images in flight, `UV_THREADPOOL_SIZE` unset, sharp 0.35.5 (libvips 8.18.7), and `@napi-rs/image` 1.16.0. The two runs are on different machines and different versions of this library, so compare rows within a table rather than across the two, treat the ratios as approximate, and rerun on your own hardware.

### Node.js

An 8 vCPU Intel Xeon @ 2.50GHz (Ubuntu 26.04, x64), Node.js v24.24.0, and `@next/safe-image-optimization` 0.0.5 with JPEG shrink-on-load (the release worker built from source). Only WebP and JPEG output: AVIF was skipped in this run, since this library can't produce it.

Completed images per second, with 4 in flight at once.

**600x450 JPEG, EXIF orientation 5 → 225px** (the input and pipeline `@napi-rs/image`'s benchmark uses)

| Library                                                  | WebP q75 | JPEG q75 |
| -------------------------------------------------------- | -------: | -------: |
| sharp                                                    |      144 |      218 |
| `@napi-rs/image`                                         |      187 |      244 |
| `@next/safe-image-optimization`                          |      283 |      539 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      350 |      718 |

**3000x2000 JPEG → 640px**

| Library                                                  | WebP q75 | JPEG q75 |
| -------------------------------------------------------- | -------: | -------: |
| sharp                                                    |     44.8 |     75.4 |
| `@napi-rs/image`                                         |     20.0 |     21.2 |
| `@next/safe-image-optimization`                          |     54.8 |     80.8 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |     60.7 |     88.4 |

And the same pipelines with only one image at a time, as latency per image in milliseconds (5 seconds per cell). Repeat runs agreed within about 7%.:

| Library                                                  | small WebP | small JPEG | large WebP | large JPEG |
| -------------------------------------------------------- | ---------: | ---------: | ---------: | ---------: |
| sharp                                                    |       24.7 |       13.4 |       77.9 |       49.4 |
| `@next/safe-image-optimization`                          |       14.0 |        6.8 |       69.0 |       47.4 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |       11.0 |        5.2 |       64.8 |       43.4 |

#### Shrink-on-load

The large input's 640px pipelines only shrink 4.7x, so they decode at half size (sharp's rule; see `crates/core/src/decode/jpeg.rs`). That's about break-even: zune-jpeg 0.5.17's reduced IDCT is scalar, and its full-size one uses AVX2, so a half-size decode is about 2-3% slower in wall time than a full-size one, and is only used because it gives sharp's output dimensions. Smaller outputs decode at 1/4 or 1/8, which is 23-27% and 50-55% faster than decoding at full size. Instruction counts (see [Instruction counts](#instruction-counts)) for the 3000x2000 input at other widths, before this change (zune-jpeg 0.5.15, always full size) and after (1920px and 1080px decode at full size, so their change is the zune-jpeg upgrade alone):

| Width  | Decoded at | WebP before | WebP after | Change | JPEG before | JPEG after | Change |
| ------ | ---------: | ----------: | ---------: | -----: | ----------: | ---------: | -----: |
| 1920px |       full |       2125M |      2080M |  -2.1% |        921M |       874M |  -5.1% |
| 1080px |       full |        851M |       804M |  -5.5% |        448M |       401M | -10.5% |
| 640px  |        1/2 |        446M |       435M |  -2.5% |        297M |       286M |  -3.7% |
| 384px  |        1/4 |        300M |       242M | -19.3% |        245M |       187M | -23.7% |
| 256px  |        1/8 |        252M |       137M | -45.6% |        226M |       111M | -50.9% |
| 128px  |        1/8 |        221M |       108M | -51.0% |        213M |       101M | -52.8% |

### Bun

An earlier run, on a 4 vCPU Intel Xeon @ 2.90GHz (Amazon Linux 2023, x64), with Bun 1.4.4 and `@next/safe-image-optimization` 0.0.2 (the prebuilt release worker from npm), before shrink-on-load. This is the only run with a `Bun.Image` row, and because the machine is Linux, its AVIF cells are empty like `@next/safe-image-optimization`'s.

Completed images per second, with 4 in flight at once, as the median of three runs. They agreed within about 7%, apart from sharp's small JPEG (17%) and large AVIF (26%) cells, which is this VM rather than anything about sharp.

**600x450 JPEG, EXIF orientation 5 → 225px**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |      165 |      245 |     14.6 |
| `@napi-rs/image`                                         |      256 |      357 |     25.6 |
| `Bun.Image`                                              |      561 |     3007 |        — |
| `@next/safe-image-optimization`                          |      202 |      294 |        — |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |      251 |      364 |        — |

**3000x2000 JPEG → 640px**

| Library                                                  | WebP q75 | JPEG q75 | AVIF q70 |
| -------------------------------------------------------- | -------: | -------: | -------: |
| sharp                                                    |     56.6 |     84.6 |      4.6 |
| `@napi-rs/image`                                         |     25.8 |     29.0 |      8.1 |
| `Bun.Image`                                              |      107 |      244 |        — |
| `@next/safe-image-optimization`                          |     24.1 |     26.9 |        — |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |     26.7 |     29.5 |        — |

And with only one image at a time, as latency per image in milliseconds (one run):

| Library                                                  | small WebP | small JPEG | large WebP | large JPEG |
| -------------------------------------------------------- | ---------: | ---------: | ---------: | ---------: |
| sharp                                                    |       19.6 |       13.0 |       75.2 |       46.7 |
| `@napi-rs/image`                                         |       18.0 |       13.9 |      172.3 |      156.4 |
| `Bun.Image`                                              |        7.7 |        1.4 |       41.1 |       18.2 |
| `@next/safe-image-optimization`                          |       19.4 |       12.8 |      169.5 |      151.8 |
| `@next/safe-image-optimization (replaceWorkerAfter: 64)` |       16.1 |       10.5 |      151.7 |      132.3 |

What stands out:

- **On the small image, the isolation is close to free.** `@next/safe-image-optimization` is 2.0x sharp for WebP and 2.5x for JPEG, and 1.5x and 2.2x `@napi-rs/image`, which both decode and encode in the Node.js process. It decodes at full size here: the image only shrinks 2x, and like sharp, that doesn't use shrink-on-load.
- **Replacing a worker after every image costs 19-25% of throughput on the small image** (the gap between the two `@next/safe-image-optimization` rows), and 9-10% on the large one. With one image at a time it shows up as about 1.5-3 ms of extra latency per small image and 4 ms per large one.
- **On the large JPEG input, `@next/safe-image-optimization` keeps up with sharp** (1.22x for WebP, 1.07x for JPEG, with 4 in flight) and is 2.7-3.8x `@napi-rs/image`, which always decodes all 6 megapixels. Both this library and libvips decode it at half size (shrink-on-load). sharp splits each image across threads, so the cores matter: this machine has twice as many as images in flight.
- **`Bun.Image` was the fastest entry in every suite it could run** in the earlier run — 1.9x to 3.4x sharp on three of the four WebP and JPEG pipelines, and 12x on the small JPEG one, where a fixed per-image cost is most of what the others are paying (1.4 ms an image against sharp's 13.0 ms with one in flight). It decodes a JPEG at a reduced DCT scale like libvips, encodes with the same libjpeg-turbo and libwebp as sharp, and does very little around them. It also decodes in the application's own process, which is what `@next/safe-image-optimization` gives up throughput to avoid.
- **Quality numbers are not comparable across encoders.** At `quality: 75`, `@napi-rs/image`'s mozjpeg produced 39.1 kB from the large input, against 24.0 kB for sharp and 23.9 kB for this library, and in the earlier run, at `quality: 70`, `@napi-rs/image` produced a 13.0 kB AVIF and sharp a 22.2 kB one. Encoding speed and file size trade against each other, so the slower encoder in a row may simply be doing more.
- **AVIF, which neither this library nor `Bun.Image` on Linux can produce, is the slowest output by a wide margin** — 15-26 images per second on the small input in the earlier run, against 165-256 for WebP.
