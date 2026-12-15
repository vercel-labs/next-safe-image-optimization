# WebAssembly backend

Alongside native worker processes, `@next/safe-image-optimization` has a WebAssembly (`wasm32-wasip1`) build of the same image processing pipeline. On FreeBSD and in [WebContainers](https://webcontainers.io/), it's installed automatically. Elsewhere, install it alongside the main package:

```sh
npm install @next/safe-image-optimization @next/safe-image-optimization-wasm32
```

Like sharp's `@img/sharp-freebsd-wasm32` and `@img/sharp-webcontainers-wasm32`, the main package has two optional dependencies, `@next/safe-image-optimization-freebsd-wasm` and `@next/safe-image-optimization-webcontainers-wasm`, which package managers only install on those platforms (with `os: ["freebsd"]` and `cpu: ["wasm32"]`). They contain the same module as `@next/safe-image-optimization-wasm32`. `@next/safe-image-optimization-wasm32` is an optional peer dependency of the main package, so when you install it directly, it's found without relying on your package manager's hoisting. It must be the same version as `@next/safe-image-optimization`: most package managers only warn about a mismatched optional peer, so the main package ignores a wasm package from another version.

## When it is used

By default, a `Pool` uses native worker processes when a native binary is available for the current platform, and otherwise falls back to the WebAssembly backend, if `@next/safe-image-optimization-wasm32` (or one of those packages) is installed. If neither is available, creating a `Pool` throws an error.

To choose the WebAssembly backend explicitly, set the `NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND=wasm` environment variable. It's read when each `Pool` is created, and creating one throws an error if `@next/safe-image-optimization-wasm32` isn't installed. Likewise, `NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND=native` requires the native backend, and throws an error if no native binary is available. `pool.backend` reports which backend a pool uses.

## How it works

The WebAssembly backend runs a pool of Node.js `worker_threads`. Each worker thread hosts its own WebAssembly instance and handles one image at a time:

- **Sandboxing:** The WebAssembly module has no access to the filesystem, network, environment variables, or arbitrary JavaScript code. Its imports are limited to a small set of stubbed WASI functions, and one function that tells the pool it has decoded the input (which takes no arguments), and are verified against an allowlist at build time.
- **Memory limits:** Each WebAssembly instance's maximum memory size is the pool's `limitMemoryBytes` option (default 512 MiB, and at least 32 MiB, the module's initial memory). The WebAssembly runtime enforces it the same way on every platform, for all of the module's memory, including its C encoders.
- **Crash and timeout recovery:** If an image exceeds a memory limit, triggers a WebAssembly trap (such as a Rust panic), or exceeds `timeoutMs()` or `decodeTimeoutMs()`, the worker thread is terminated and replaced before the next request.

Compared to native worker processes, the WebAssembly backend runs anywhere Node.js runs (with the same `@next/safe-image-optimization-wasm32` package on every platform), but image processing is slower and runs in threads within the Node.js process rather than separate OS processes (`forkServer` is ignored).

## Building and testing from source

Building the WebAssembly module requires the `wasm32-wasip1` Rust target and [wasi-sdk](https://github.com/WebAssembly/wasi-sdk) (used to compile the `libwebp` and `mozjpeg` C encoders):

```sh
rustup target add wasm32-wasip1
WASI_SDK_PATH=/path/to/wasi-sdk pnpm build:wasm
# Or for an optimized release build, which also needs binaryen's wasm-opt:
WASI_SDK_PATH=/path/to/wasi-sdk BINARYEN_PATH=/path/to/binaryen pnpm build:wasm:release

# Builds the module first (or `pnpm test:wasm:release`).
WASI_SDK_PATH=/path/to/wasi-sdk pnpm test:wasm
```

`BINARYEN_PATH` is an extracted [binaryen release](https://github.com/WebAssembly/binaryen/releases) (CI's version is in `.github/workflows/build_and_test.yml`).

The module is in `target/wasm32-wasip1/debug/nsio_wasm.wasm`, or for release builds, `target/wasm32-wasip1/release/nsio_wasm.opt.wasm` (cargo's output after wasm-opt). To use it from another project, set `NEXT_SAFE_IMAGE_OPTIMIZATION_WASM_PATH` to its path.
