import { availableParallelism } from 'node:os'

import { resolve } from 'node:path'

import { NativeBackend, findWorker } from './native.js'
import { MAX_JSON_BYTES, VERSION, encodeOptions, invalidOptions } from './protocol.js'
import type {
  Backend,
  LimitOptions,
  RequestKind,
  RequestOptions,
  Response,
  TransformOptions,
  Unchecked,
} from './protocol.js'
import type * as generated from './protocol.generated.js'
import { WASM_PACKAGE, WasmBackend, findWasm } from './wasm.js'

export type InputFormat = `${generated.InputFormat}`
export type OutputFormat = `${generated.OutputFormat}`
export type Kernel = `${generated.Kernel}`
/**
 * What to do with animated input (see `Pipeline.animated()`). PNG (APNG), WebP, and AVIF count as
 * animated if their header declares an animation, and GIF if it has more than one frame.
 * - `'first-frame'`: decode only the first frame.
 * - `'reject'`: reject animated input with `ERR_ANIMATED`, before decoding it.
 */
export type Animated = `${generated.Animated}`
/** `AvifOptions.chromaSubsampling`. */
export type ChromaSubsampling = `${generated.ChromaSubsampling}`

/** The encoded image, in memory (never a file path). `Buffer` and `Uint8Array` are `ArrayBufferView`s. */
export type Input = ArrayBufferView | ArrayBuffer | SharedArrayBuffer

export type BackendName = 'native' | 'wasm'

// These doc comments may be shown by the TypeScript LSP. Keep these doc comments in sync with the
// repo's `README.md`.
export interface PoolOptions {
  /**
   * How many processes (or WASM instances) can be used to process requests in parallel. Workers are
   * created lazily. Each worker processes a single image at a time.
   *
   * When `allowThreads` is enabled, some encoders may use multiple threads per image, so this
   * limits concurrent images rather than total CPU usage.
   *
   * Default: `os.availableParallelism()`
   */
  maxWorkers?: number
  /**
   * The number of images a worker process (or WASM instance) processes, one after another, before
   * it's terminated and replaced.
   *
   * If there is a vulnerability in an image codec, a malicious input image could corrupt memory in
   * a worker, leaking information across requests. A limit of `1` ensures that memory is not shared
   * across requests. A value of `0` means workers can be reused indefinitely (not recommended).
   *
   * Increasing this limit can improve performance on platforms where spawning a new process is
   * expensive.
   *
   * Any value other than `1` disables `cpuTimeoutMs()`. `timeoutMs()` and `decodeTimeoutMs()` are
   * unaffected.
   *
   * Default: 64 on Windows (without WASM), and 1 everywhere else
   */
  replaceWorkerAfter?: number
  /**
   * How long to keep an idle worker alive after processing an image. This has no effect if
   * `replaceWorkerAfter` is 1. A value of 0 never cleans up idle processes.
   *
   * Default: `10_000` (10 seconds)
   */
  idleTimeoutMs?: number
  /**
   * Uses a lightweight fork server process and the `fork()` call to create new workers on macOS
   * and Linux. This reduces the overhead of creating new processes compared to `posix_spawn()`.
   *
   * Forked workers share the same address space layout which can reduce the effectiveness of
   * [ASLR]. For added security, you can turn this feature off.
   *
   * This depends on unsupported parts of [Node.js `'ipc'` channel API][ipc]. Bun and Deno are
   * compatible with our implementation.
   *
   * Ignored on Windows and when using WASM.
   *
   * [ASLR]: https://en.wikipedia.org/wiki/Address_space_layout_randomization
   * [ipc]: https://nodejs.org/api/child_process.html#optionsstdio
   *
   * Default: `true`
   */
  forkServer?: boolean
  /**
   * Lets the AVIF and WebP encoders use threads (see `avif()` and `webp()`), so that each image
   * encodes faster.
   *
   * This weakens the sandbox: Linux's seccomp filter must allow starting threads, so a compromised
   * worker could start any number of them. `cpuTimeoutMs()` still limits their total CPU time.
   *
   * Ignored when using WASM.
   *
   * Default: `false`
   */
  allowThreads?: boolean
  /**
   * Never dynamically load libavif for AVIF encoding. A no-op when using WASM.
   *
   * This is equivalent to setting the `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF=1` environment
   * variable.
   *
   * Default: `false`
   */
  disableLibAvif?: boolean
  /**
   * The maximum memory each worker may use, in bytes, including the input image. A worker that
   * exceeds it is stopped, and its image fails with `ERR_LIMIT_EXCEEDED_MEMORY`.
   *
   * - On Linux, this is enforced by the OS using [`RLIMIT_DATA`], covering all of the worker's
   *   memory, including the C encoders (`libwebp`, `mozjpeg`, and `libavif`).
   * - On WASM, this is the maximum size of each instance's [`WebAssembly.Memory`] (at least
   *   32 MiB).
   * - On macOS and Windows, the worker's allocator tracks live allocations, including the C
   *   encoders `libwebp` and `mozjpeg`. Because `libavif` is loaded at runtime, its allocations
   *   aren't tracked; instead, AVIF encoding checks an estimate of its working memory against
   *   this limit.
   *
   * Before allocating, decoders and resizing also reject output buffers that exceed this limit on
   * their own, producing a more specific error message.
   *
   * 0 means no limit (not recommended).
   *
   * [`RLIMIT_DATA`]: https://sourceware.org/glibc/manual/2.44/html_node/Limits-on-Resources.html#index-struct-rlimit64
   * [`WebAssembly.Memory`]: https://developer.mozilla.org/en-US/docs/WebAssembly/Reference/JavaScript_interface/Memory
   *
   * Default: 512 MiB
   */
  limitMemoryBytes?: number
}

/**
 * Always like sharp's default `fit: 'cover'`, with the default `position: 'centre'`: the aspect
 * ratio is kept, and with both a width and a height, the excess is cropped, centered. Without one
 * of them, it's computed from the aspect ratio.
 */
export interface ResizeOptions {
  width?: number
  height?: number
  /** Default: `'lanczos3'`. */
  kernel?: Kernel
  withoutEnlargement?: boolean
  withoutReduction?: boolean
}

/** Output is always 4:2:0, with optimized Huffman tables, like sharp's defaults. */
export interface JpegOptions {
  /** 1-100. Default: 80. */
  quality?: number
  /**
   * Encode with mozjpeg instead of `jpeg-encoder`, with sharp's mozjpeg preset: progressive, trellis
   * quantization, overshoot deringing, scan optimization, and quantization table 3. Smaller files,
   * but slower. Output is progressive with mozjpeg, and baseline without it. Default: `false`.
   */
  mozjpeg?: boolean
}

export interface PngOptions {
  /** zlib compression level, 0-9. Default: 6. */
  compressionLevel?: number
  /** Default: `true` (sharp defaults to `false`). */
  adaptiveFiltering?: boolean
}

export interface WebpOptions {
  /** 1-100. Default: 80. */
  quality?: number
  /** 0-100. Default: 100. */
  alphaQuality?: number
  lossless?: boolean
  nearLossless?: boolean
  smartSubsample?: boolean
  /** 0 (fastest) to 6 (slowest). Default: 4. */
  effort?: number
  /**
   * Encode parts of the image on a second thread. Requires the pool's `allowThreads`. Default:
   * `true` with `allowThreads` if `os.availableParallelism() >= 4`, otherwise `false`.
   */
  extraThread?: boolean
}

export interface GifOptions {
  /** 1 (fastest) to 10 (slowest). Default: 7. */
  effort?: number
}

/**
 * AVIF output needs libavif 1.x, built with libaom, installed on the system (see
 * `Pool.outputFormats()`). Output is 8-bit. The defaults are sharp's.
 */
export interface AvifOptions {
  /** 1-100. Default: 50. */
  quality?: number
  /** Ignores `quality` and `chromaSubsampling`. Default: `false`. */
  lossless?: boolean
  /** 0 (fastest) to 9 (slowest). Default: 4. */
  effort?: number
  /** Default: `'4:4:4'`. Grayscale images are always 4:0:0. */
  chromaSubsampling?: ChromaSubsampling
  /**
   * 1-64. More than 1 requires the pool's `allowThreads`. Default: with `allowThreads`, half of
   * `os.availableParallelism()` (rounded down, 1-4); otherwise 1.
   */
  threads?: number
}

/**
 * Why AVIF output isn't supported (see `Pool.outputFormats()`).
 * - `'DISABLED'`: the `disableLibAvif` pool option, or
 *   `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF=1`.
 * - `'UNSUPPORTED_PLATFORM'`: the backend can't load libavif (wasm, or the statically linked musl
 *   worker, which is only used on Linux distributions with musl, or if there's no glibc worker).
 * - `'NOT_FOUND'`: libavif couldn't be loaded. `message` has the loader's error for each place it
 *   looked, like a missing file, or a missing dependency (such as libaom).
 * - `'MISSING_SYMBOL'`, `'UNSUPPORTED_VERSION'`: the library isn't libavif 1.x.
 * - `'NO_AOM_ENCODER'`: libavif wasn't built with libaom. Other AV1 encoders (rav1e and SVT-AV1)
 *   aren't supported.
 */
export type AvifUnsupportedReason = `${generated.AvifUnsupportedReason}`

/** The libavif that the workers loaded. */
export interface AvifLibrary {
  /** The file name or path it was loaded from. */
  file: string
  /** Like `'1.2.1'`. */
  version: string
  /** libavif's codecs and their versions, like `'aom [enc/dec]:3.12.1'`. */
  codecs?: string
}

/** Which output formats the pool's workers support (`Pool.outputFormats()`). */
export interface OutputFormats {
  /** Always supported. */
  jpeg: { supported: true }
  /** Always supported. */
  png: { supported: true }
  /** Always supported. */
  webp: { supported: true }
  /** Always supported. */
  gif: { supported: true }
  /** Needs libavif (see `Pool.outputFormats()`). */
  avif:
    | { supported: true; library?: AvifLibrary }
    | { supported: false; reason: AvifUnsupportedReason; message: string }
}

// make sure any changes to OutputInfo is documented in the repo's README.md
export interface OutputInfo<F extends OutputFormat = OutputFormat> {
  format: F
  width: number
  height: number
  channels: number
}

export interface Metadata {
  format: InputFormat
  /** Stored width, before applying the EXIF orientation. */
  width: number
  /** Stored height, before applying the EXIF orientation. */
  height: number
  hasAlpha: boolean
  /** EXIF orientation, 1-8. 1 if absent. */
  orientation: number
  /** Whether the image has an embedded ICC profile. */
  hasProfile: boolean
  /** Dimensions after applying the EXIF orientation. */
  autoOrient: { width: number; height: number }
}

export interface MetadataOptions {
  /**
   * Aborts processing: the image is removed from the queue, or the worker processing it is killed.
   * The promise rejects with `signal.reason`.
   */
  signal?: AbortSignal
}

export interface ToBufferOptions extends MetadataOptions {
  resolveWithObject?: boolean
}

/**
 * `SafeImageOptimizationError`'s codes:
 * - `ERR_UNSUPPORTED_INPUT_FORMAT`: the input's format isn't supported, or isn't allowed by
 *   `allowInputFormats()`.
 * - `ERR_UNSUPPORTED_OUTPUT_FORMAT`: the output format isn't supported: AVIF without libavif (see
 *   `Pool.outputFormats()`).
 * - `ERR_ANIMATED`: the input is animated, with `animated('reject')`.
 * - `ERR_LIMIT_EXCEEDED_INPUT_PIXELS`: the input image exceeded `limitInputPixels()` (or a
 *   decoder's own maximum dimensions).
 * - `ERR_LIMIT_EXCEEDED_OUTPUT_BYTES`: the encoded image exceeded `limitOutputBytes()`.
 * - `ERR_LIMIT_EXCEEDED_MEMORY`: processing would exceed, or exceeded, the pool's
 *   `limitMemoryBytes` (or the worker ran out of memory for another reason, such as the system
 *   running out). Best-effort: an encoder that runs out of memory (AVIF's, in particular) may
 *   fail with `ERR_ENCODE_FAILED` instead.
 * - `ERR_DECODE_FAILED`, `ERR_ENCODE_FAILED`: the input is invalid, or encoding failed.
 * - `ERR_INTERNAL`: a bug.
 * - `ERR_TIMEOUT`: processing took longer than `timeoutMs()`, or decoding took longer than
 *   `decodeTimeoutMs()`.
 * - `ERR_WORKER_CRASHED`: the worker crashed, was killed (including for exceeding `cpuTimeoutMs()`),
 *   or sent an invalid response.
 * - `ERR_WORKER_SPAWN`: the worker couldn't be started.
 * - `ERR_BACKEND_UNAVAILABLE`: thrown by `new Pool()` (and `defaultPool()`) if there's no native
 *   worker binary for this platform and `@next/safe-image-optimization-wasm32` isn't installed (or
 *   is from another version), or `NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND` chose a backend that isn't
 *   available.
 * - `ERR_POOL_CLOSED`: the pool was closed before the image was submitted, or destroyed before it
 *   finished.
 *
 * Invalid options throw (or reject with) a `TypeError` instead, with the code `ERR_INVALID_OPTIONS`.
 */
export type ErrorCode =
  | Exclude<`${generated.ErrorCode}`, 'ERR_INVALID_OPTIONS'>
  | 'ERR_TIMEOUT'
  | 'ERR_WORKER_CRASHED'
  | 'ERR_WORKER_SPAWN'
  | 'ERR_BACKEND_UNAVAILABLE'
  | 'ERR_POOL_CLOSED'

/**
 * Errors from processing an image (see `ErrorCode`). Invalid options are `TypeError`s instead. Most
 * are only validated by the worker, so `toBuffer()` or `metadata()` rejects with them. The input,
 * the pool and its options, `timeoutMs()`, `decodeTimeoutMs()`, `cpuTimeoutMs()`,
 * `limitOutputBytes()`, `rotate()` without an angle, and the thread options of `avif()` and `webp()`
 * throw immediately.
 */
export class SafeImageOptimizationError extends Error {
  readonly code: ErrorCode

  constructor(code: ErrorCode, message: string) {
    super(message)
    this.name = 'SafeImageOptimizationError'
    this.code = code
  }
}

function invalid(name: string, expected: string, value: unknown): TypeError {
  return invalidOptions(
    `Expected ${expected} for ${name} but received ${String(value)} of type ${typeof value}`,
  )
}

function checkInteger(name: string, value: unknown, min: number): number {
  if (typeof value !== 'number' || !Number.isInteger(value) || value < min) {
    throw invalid(name, `integer of at least ${min}`, value)
  }
  return value
}

function checkBoolean(name: string, value: unknown): boolean {
  if (typeof value !== 'boolean') {
    throw invalid(name, 'boolean', value)
  }
  return value
}

/** Any number of at least 0 (not just integers): JS timers accept floats, and `cpuTimeoutMs` rounds up. */
function checkMs(name: string, value: unknown): number {
  if (typeof value !== 'number' || !(value >= 0)) {
    throw invalid(name, 'number of at least 0', value)
  }
  return value
}

/**
 * A shallow copy, so that later changes to `options` don't apply. The worker validates what's in
 * it, and rejects unknown fields.
 */
function copyOptions<T extends object>(options: T | null | undefined): Partial<T> {
  if (options == null) {
    return {}
  }
  if (typeof options !== 'object' || Array.isArray(options)) {
    throw invalid('options', 'object', options)
  }
  return { ...options }
}

function optional<T, U>(value: T | undefined, check: (value: T) => U): U | undefined {
  return value === undefined ? undefined : check(value)
}

function checkOneOf<T extends string>(name: string, value: unknown, allowed: readonly T[]): T {
  if (!allowed.includes(value as T)) {
    throw invalid(name, `one of ${allowed.join(', ')}`, value)
  }
  return value as T
}

function checkSignal(signal: unknown): AbortSignal | undefined {
  if (signal !== undefined && !(signal instanceof AbortSignal)) {
    throw invalid('signal', 'AbortSignal', signal)
  }
  return signal
}

function toUint8Array(input: Input): Uint8Array {
  if (input instanceof Uint8Array) {
    return input
  }
  if (input instanceof ArrayBuffer || input instanceof SharedArrayBuffer) {
    return new Uint8Array(input)
  }
  if (ArrayBuffer.isView(input)) {
    return new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
  }
  throw invalid('input', 'Buffer, Uint8Array, ArrayBuffer, or ArrayBufferView', input)
}

/** Same as `DEFAULT_OUTPUT_BYTES` in `crates/core/src/limits.rs`. */
const DEFAULT_LIMIT_OUTPUT_BYTES = 128 * 1024 * 1024
/** Same as `DEFAULT_MEMORY` in `crates/core/src/limits.rs`. */
const DEFAULT_LIMIT_MEMORY_BYTES = 512 * 1024 * 1024
/** Next.js's default `experimental.imgOptTimeoutInSeconds`. */
const DEFAULT_TIMEOUT_MS = 7_000
const BACKENDS: readonly BackendName[] = ['native', 'wasm']
const BACKEND_VARIABLE = 'NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND'
const DISABLE_LIBAVIF_VARIABLE = 'NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF'
const DISABLE_LIBAVIF_HOMEBREW_VARIABLE = 'NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF_HOMEBREW'
const LIBAVIF_PATH_VARIABLE = 'NEXT_SAFE_IMAGE_OPTIMIZATION_LIBAVIF_PATH'

/** @internal `Pool.run()`'s options, already validated. */
export interface InternalRunOptions {
  limitOutputBytes?: number
  timeoutMs?: number
  decodeTimeoutMs?: number
  signal?: AbortSignal
}

/** Also returns the resolved `replaceWorkerAfter` (including the backend's default). */
function createBackend(options: PoolOptions): {
  backend: Backend
  replaceWorkerAfter: number
  allowThreads: boolean
} {
  const maxWorkers =
    optional(options.maxWorkers, (v) => checkInteger('maxWorkers', v, 1)) ?? availableParallelism()
  const idleTimeoutMs =
    optional(options.idleTimeoutMs, (v) => checkMs('idleTimeoutMs', v)) ?? 10_000
  const memoryLimit =
    optional(options.limitMemoryBytes, (v) => checkInteger('limitMemoryBytes', v, 0)) ??
    DEFAULT_LIMIT_MEMORY_BYTES
  const forkServer = optional(options.forkServer, (v) => checkBoolean('forkServer', v)) ?? true
  const disableLibAvif =
    optional(options.disableLibAvif, (v) => checkBoolean('disableLibAvif', v)) ?? false
  const allowThreads =
    optional(options.allowThreads, (v) => checkBoolean('allowThreads', v)) ?? false
  const replaceWorkerAfter = optional(options.replaceWorkerAfter, (v) =>
    checkInteger('replaceWorkerAfter', v, 0),
  )
  const backend = process.env[BACKEND_VARIABLE] || undefined
  if (backend !== undefined) {
    checkOneOf(BACKEND_VARIABLE, backend, BACKENDS)
  }
  const unavailable = (message: string) =>
    new SafeImageOptimizationError('ERR_BACKEND_UNAVAILABLE', message)
  const wasm = (context: string) => {
    const found = findWasm()
    if (found === undefined) {
      throw unavailable(`${context}Install ${WASM_PACKAGE} to use the wasm backend.`)
    }
    if ('mismatched' in found) {
      throw unavailable(
        `${context}${found.mismatched} doesn't match this package's version. Install ` +
          `${WASM_PACKAGE}@${VERSION} to use the wasm backend.`,
      )
    }
    const wasmReplaceWorkerAfter = replaceWorkerAfter ?? 1
    return {
      backend: new WasmBackend({
        wasmPath: found.path,
        maxWorkers,
        idleTimeoutMs,
        replaceWorkerAfter: wasmReplaceWorkerAfter,
        memoryLimit,
      }),
      replaceWorkerAfter: wasmReplaceWorkerAfter,
      allowThreads,
    }
  }
  if (backend === 'wasm') {
    return wasm('')
  }
  const worker = findWorker()
  if (worker === undefined) {
    const noNative = `There's no native worker binary for ${process.platform}-${process.arch}.`
    if (backend === 'native') {
      throw unavailable(noNative)
    }
    return wasm(`${noNative} `)
  }
  const libavifPath = process.env[LIBAVIF_PATH_VARIABLE] || undefined
  const nativeReplaceWorkerAfter = replaceWorkerAfter ?? (process.platform === 'win32' ? 64 : 1)
  const native = new NativeBackend({
    workerPath: worker.path,
    libavif: {
      disabled: disableLibAvif || process.env[DISABLE_LIBAVIF_VARIABLE] === '1',
      homebrew: process.env[DISABLE_LIBAVIF_HOMEBREW_VARIABLE] !== '1',
      path: libavifPath === undefined ? undefined : resolve(libavifPath),
    },
    maxWorkers,
    idleTimeoutMs,
    replaceWorkerAfter: nativeReplaceWorkerAfter,
    memoryLimit,
    forkServer,
    allowThreads,
    // Local builds show the worker's stderr. Installed ones discard it (rav1d logs errors there).
    inheritStderr: worker.local,
  })
  return { backend: native, replaceWorkerAfter: nativeReplaceWorkerAfter, allowThreads }
}

/**
 * A pool of workers (processes, or threads running wasm) that process images, one image per worker
 * at a time. Workers are started on demand, and exit when idle or after `replaceWorkerAfter`
 * images. A worker that crashes or times out is replaced.
 *
 * Idle workers don't keep the process alive, so a pool doesn't need to be closed. To stop its
 * workers, call `close()` (or use `await using`), or `destroy()`.
 */
export class Pool {
  /**
   * `'native'` processes images in worker processes. `'wasm'` processes them in worker threads,
   * with a wasm build. The `NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND` environment variable chooses one
   * (read when the pool is created). Otherwise, it's `'native'`, falling back to `'wasm'` if
   * there's no native worker binary for this platform. The wasm build is in a separate package,
   * `@next/safe-image-optimization-wasm32`, which is only installed by default on FreeBSD and
   * WebContainers.
   *
   * `NEXT_SAFE_IMAGE_OPTIMIZATION_WORKER_PATH` and `NEXT_SAFE_IMAGE_OPTIMIZATION_WASM_PATH` replace
   * the installed worker binary and wasm module with other files, like local builds.
   */
  readonly backend: BackendName
  #backend: Backend
  #closed = false
  /**
   * @internal Whether to send `cpuTimeoutMs()` to workers. `RLIMIT_CPU` counts a worker's total CPU
   * time, so only for workers that process a single image.
   */
  readonly limitsCpuTime: boolean
  /** @internal The `allowThreads` option. */
  readonly allowThreads: boolean

  constructor(options: PoolOptions = {}) {
    const { backend, replaceWorkerAfter, allowThreads } = createBackend(options)
    this.#backend = backend
    this.backend = backend.name
    this.limitsCpuTime = replaceWorkerAfter === 1
    this.allowThreads = allowThreads
  }

  /** Creates a pipeline that processes `input` with this pool's workers. */
  prepare(input: Input): Pipeline<NoOutputFormat> {
    return new Pipeline(this, input)
  }

  /**
   * Shuts the pool down gracefully: images submitted from now on reject with `ERR_POOL_CLOSED`,
   * but the ones already submitted (including queued ones) are still processed. Resolves once
   * they've finished and every worker has exited. Calling it again returns the same promise.
   *
   * `await using pool = new Pool()` calls this at the end of the scope.
   */
  close(): Promise<void> {
    this.#closed = true
    return this.#backend.close()
  }

  /**
   * Shuts the pool down immediately: kills every worker, and rejects images that are queued or
   * being processed (and ones submitted later) with `ERR_POOL_CLOSED`. Resolves once every worker
   * has exited. Can also be called after `close()`, to stop waiting for its images.
   */
  destroy(): Promise<void> {
    this.#closed = true
    return this.#backend.destroy()
  }

  /** @internal */
  async run<K extends RequestKind>(
    input: Uint8Array,
    kind: K,
    options: NonNullable<RequestOptions[K]>,
    { limitOutputBytes, timeoutMs, decodeTimeoutMs, signal }: InternalRunOptions = {},
  ): Promise<Extract<Response, { kind: K }>> {
    signal?.throwIfAborted()
    if (this.#closed) {
      throw new SafeImageOptimizationError('ERR_POOL_CLOSED', 'the pool is closed')
    }
    const result = await this.#backend.run(input, encodeOptions({ [kind]: options }), {
      kind,
      outputFormat:
        kind === 'transform' ? (options as Unchecked<TransformOptions>).format : undefined,
      timeoutMs,
      decodeTimeoutMs,
      // The worker only checks the encoded image against `limitOutputBytes`, so allow for the
      // JSON's 4-byte length and the JSON too. A `limitOutputBytes` of 0 is no limit.
      maxResponseBytes:
        limitOutputBytes === 0
          ? Number.MAX_SAFE_INTEGER
          : 4 + MAX_JSON_BYTES + (limitOutputBytes ?? DEFAULT_LIMIT_OUTPUT_BYTES),
      signal,
    })
    if (result.aborted) {
      throw signal!.reason
    }
    if (result.error) {
      throw new SafeImageOptimizationError(result.error.code as ErrorCode, result.error.message)
    }
    const response = result.response!
    if (response.kind === 'error') {
      if (response.code === 'ERR_INVALID_OPTIONS') {
        throw invalidOptions(response.message)
      }
      throw new SafeImageOptimizationError(response.code, response.message)
    }
    // The backend checked that it matches `kind`.
    return response as Extract<Response, { kind: K }>
  }

  /**
   * Which output formats this pool's workers support. JPEG, PNG, WebP, and GIF are always
   * supported. AVIF needs the system's `libavif` (1.x, built with `libaom`), which the native
   * backend's workers load when they start (on unix, in the fork server, before forking). Encoding
   * AVIF without it fails with `ERR_UNSUPPORTED_OUTPUT_FORMAT` and the same `message`. The wasm
   * backend never supports AVIF output.
   *
   * The worker uses the platform's default library search path for `libavif.so.16` on Linux,
   * `libavif.16.dylib` on macOS (then Homebrew's `/opt/homebrew/lib` on Apple Silicon), and
   * `avif.dll` on Windows. On macOS and Windows, the search can include the application's working
   * directory. The application's `LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`, and `PATH` are omitted
   * from the worker environment. The pool reads the following settings when it is created.
   * The `disableLibAvif` pool option also disables loading.
   * - `NEXT_SAFE_IMAGE_OPTIMIZATION_LIBAVIF_PATH`: load `libavif` from this file only (relative
   *   paths are resolved against the current working directory). On Windows, its dependencies (like
   *   vcpkg's `aom.dll`) are also looked up in its directory.
   * - `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF=1`: disable `libavif` loading.
   * - `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF_HOMEBREW=1`: don't fall back to Homebrew's
   *   `libavif` on macOS.
   *
   * Each call queries a worker (waiting if all workers are busy) and rejects if the worker fails.
   */
  async outputFormats(): Promise<OutputFormats> {
    const { avif } = await this.run(new Uint8Array(), 'capabilities', {})
    const formats: OutputFormats = {
      jpeg: { supported: true },
      png: { supported: true },
      webp: { supported: true },
      gif: { supported: true },
      avif: avif.supported
        ? {
            supported: true,
            library: { file: avif.library, version: avif.version, codecs: avif.codecs },
          }
        : { supported: false, reason: avif.reason, message: avif.message },
    }
    return formats satisfies Record<OutputFormat, unknown>
  }

  /** `close()`. */
  [Symbol.asyncDispose](): Promise<void> {
    return this.close()
  }
}

let globalPool: Pool | undefined

/**
 * A shared pool, created with default options on first use. Closing it closes it for every caller,
 * and later calls return the same (closed) pool.
 */
export function defaultPool(): Pool {
  globalPool ??= new Pool()
  return globalPool
}

declare const noOutputFormat: unique symbol
/**
 * A `Pipeline`'s output format before `jpeg()`, `png()`, `webp()`, `gif()`, or `avif()` is called. A symbol
 * (that only exists in the types), not `undefined`, so that `toBuffer()` requires a format even
 * without `strictNullChecks`.
 */
export type NoOutputFormat = typeof noOutputFormat

/**
 * A chainable image processing pipeline, similar to a sharp instance, created by `Pool.prepare()`.
 * Operations always run in this order, regardless of call order: auto-orient, rotate, resize.
 *
 * A pipeline can process its input more than once (e.g. `metadata()`, then `toBuffer()`).
 *
 * `F` is the output format, set by calling exactly one of `jpeg()`, `png()`, `webp()`, `gif()`, or
 * `avif()`.
 * The types require it before `toBuffer()`, and reject calling a second one. Like the other
 * methods, they modify the pipeline and return it, so use the pipeline they return.
 */
export class Pipeline<out F extends OutputFormat | NoOutputFormat = OutputFormat | NoOutputFormat> {
  #input: Uint8Array
  #pool: Pool
  #limits: Unchecked<LimitOptions> = {}
  /** Validated here, because the response's maximum size depends on it. */
  #limitOutputBytes: number | undefined
  /** 0 is no limit. */
  #timeoutMs = DEFAULT_TIMEOUT_MS
  /** 0 is no limit, and `undefined` is half of `#timeoutMs`. */
  #decodeTimeoutMs: number | undefined
  /** 0 is no limit, and `undefined` is `#timeoutMs * #encodeThreads`. */
  #cpuTimeoutMs: number | undefined
  #autoOrient = false
  #rotate: unknown
  #resize: ResizeOptions | undefined
  #output: Pick<Unchecked<TransformOptions>, 'format' | 'jpeg' | 'png' | 'webp' | 'gif' | 'avif'> =
    {}
  /** How many threads the encoder may use, for `cpuTimeoutMs()`'s default. */
  #encodeThreads = 1
  /** Aborted when the pipeline is disposed. */
  #disposed = new AbortController()
  #pending = new Set<Promise<unknown>>()

  /** @internal Use `Pool.prepare()`. */
  constructor(pool: Pool, input: Input) {
    this.#pool = pool
    this.#input = toUint8Array(input)
  }

  /**
   * Rejects input images where `width * height` exceeds this, with
   * `ERR_LIMIT_EXCEEDED_INPUT_PIXELS`. 0 means no limit (not recommended). Default: `268402689` (`0x3FFF * 0x3FFF`), like sharp.
   *
   * For SVGs, this applies to the natural size and the rendered size, but **not** to raster images
   * embedded in the SVG (`<image href="data:...">`). Those are only bounded by the pool's
   * `limitMemoryBytes` and `timeoutMs()`.
   */
  limitInputPixels(pixels: number): this {
    this.#limits.limitInputPixels = pixels
    return this
  }

  /**
   * The maximum size in bytes of the encoded image. Larger output is rejected with
   * `ERR_LIMIT_EXCEEDED_OUTPUT_BYTES`. The pool also enforces it when it reads the worker's response, so a
   * misbehaving worker can't make it buffer more. 0 means no limit (not recommended).
   * Default: 128 MiB.
   */
  limitOutputBytes(bytes: number): this {
    this.#limitOutputBytes = checkInteger('limitOutputBytes', bytes, 0)
    this.#limits.limitOutputBytes = bytes
    return this
  }

  /**
   * Rejects input in any other format with `ERR_UNSUPPORTED_INPUT_FORMAT`, before decoding it. The format
   * is always detected from the input's contents. Must not be empty. Default: every `InputFormat`
   * except `'svg'`, which must be allowed explicitly: the pixel limit doesn't apply to raster images
   * embedded in an SVG (see `limitInputPixels()`).
   */
  allowInputFormats(formats: readonly InputFormat[]): this {
    this.#limits.allowedInputFormats = Array.isArray(formats) ? [...formats] : formats
    return this
  }

  /** What to do with animated input (see `Animated`). Default: `'first-frame'`. */
  animated(mode: Animated): this {
    this.#limits.animated = mode
    return this
  }

  /**
   * Limits the wall time of processing, in milliseconds (like sharp's `timeout()`, which takes whole
   * seconds). The time starts when a worker picks up the image, not while it waits for a free
   * worker. The worker is killed when the time runs out, so this works even if a decoder hangs.
   *
   * Default: 7000 (7 seconds, like Next.js's `experimental.imgOptTimeoutInSeconds`). 0 means no
   * limit (not recommended): an image that's slow to process could occupy a worker indefinitely.
   */
  timeoutMs(ms: number): this {
    this.#timeoutMs = checkMs('timeoutMs', ms)
    return this
  }

  /**
   * Limits the wall time of decoding the input, in milliseconds. It starts with `timeoutMs()`, and
   * stops once the worker reports that it has decoded the image, so only `timeoutMs()` applies to
   * the rest (resizing and encoding). Decoding is usually much faster than encoding, so this can be
   * much stricter than `timeoutMs()`, which makes images that are slow to decode fail sooner. Like
   * `timeoutMs()`, the worker is killed when the time runs out, and it fails with `ERR_TIMEOUT`.
   *
   * `metadata()` only decodes the header, so this applies to all of it.
   *
   * A compromised worker could report that it has decoded the image early, so this doesn't replace
   * `timeoutMs()`. 0 means no limit.
   *
   * Default: half of `timeoutMs()` (no limit if `timeoutMs()` is 0).
   */
  decodeTimeoutMs(ms: number): this {
    this.#decodeTimeoutMs = checkMs('decodeTimeoutMs', ms)
    return this
  }

  /**
   * Limits the CPU time that processing may use, in milliseconds. Unlike `timeoutMs()`, which is a
   * timer in this process, the OS enforces this one, using the worker's [`RLIMIT_CPU`], so it still
   * applies when the event loop is blocked, and doesn't count time that the worker spent waiting for
   * a CPU on a busy machine. When it runs out, the OS kills the worker, and the request rejects with
   * `ERR_WORKER_CRASHED` (not `ERR_TIMEOUT`: the pool can't tell this apart from other ways a worker
   * could be killed by the operating system).
   *
   * `RLIMIT_CPU` counts a worker's total CPU time in whole seconds, so the limit is rounded up to
   * whole seconds (allowing up to a second more) and is only enforced when the pool's
   * `replaceWorkerAfter` is 1 (the default, except on Windows). Only supported by native workers on
   * Linux and macOS. 0 means no limit.
   *
   * The limit counts every thread's CPU time. Default: `timeoutMs()` times the encoder's number of
   * threads (no limit if `timeoutMs()` is 0).
   *
   * [`RLIMIT_CPU`]: https://sourceware.org/glibc/manual/2.44/html_node/Limits-on-Resources.html#index-RLIMIT_005fCPU
   */
  cpuTimeoutMs(ms: number): this {
    this.#cpuTimeoutMs = checkMs('cpuTimeoutMs', ms)
    return this
  }

  /** `#limits`, with the CPU time limit if the pool's workers can enforce it. */
  #requestLimits(threads = 1): Unchecked<LimitOptions> {
    if (!this.#pool.limitsCpuTime) {
      return this.#limits
    }
    // The worker only accepts integers. Beyond `MAX_SAFE_INTEGER` (like `Infinity`) is no limit.
    const ms = Math.ceil(this.#cpuTimeoutMs ?? this.#timeoutMs * threads)
    return { ...this.#limits, cpuTimeoutMs: Number.isSafeInteger(ms) ? ms : 0 }
  }

  /**
   * Rotates and flips the image using its EXIF orientation, which is then stripped (like all
   * metadata). Runs before `rotate()` and `resize()`, regardless of call order.
   */
  autoOrient(): this {
    this.#autoOrient = true
    return this
  }

  /**
   * Rotates clockwise by `angle` degrees, which must be a multiple of 90 (negative angles rotate
   * counterclockwise). Calling it again replaces the angle. This ignores the EXIF orientation, unless
   * `autoOrient()` is also called, which runs first.
   *
   * Unlike sharp's, this doesn't auto-orient without an angle: `rotate()` throws a `TypeError`. Use
   * `autoOrient()` instead.
   */
  rotate(angle: number): this {
    if (angle === undefined) {
      throw invalidOptions(
        'rotate() requires an angle. To rotate using the EXIF orientation, use autoOrient().',
      )
    }
    this.#rotate = angle
    return this
  }

  /**
   * Unlike sharp's, this only takes an options object: `resize({ width: 640 })`, not
   * `resize(640)`. Calling it again replaces the options.
   */
  resize(options: ResizeOptions): this {
    if (options === null || typeof options !== 'object' || Array.isArray(options)) {
      throw invalidOptions(
        `resize() requires an options object, like resize({ width, height }), but received ${String(options)}`,
      )
    }
    this.#resize = { ...options }
    return this
  }

  jpeg(this: Pipeline<NoOutputFormat>, options?: JpegOptions): Pipeline<'jpeg'> {
    this.#output = { format: 'jpeg', jpeg: copyOptions(options) }
    this.#encodeThreads = 1
    return this as unknown as Pipeline<'jpeg'>
  }

  png(this: Pipeline<NoOutputFormat>, options?: PngOptions): Pipeline<'png'> {
    this.#output = { format: 'png', png: copyOptions(options) }
    this.#encodeThreads = 1
    return this as unknown as Pipeline<'png'>
  }

  /** Throws if `extraThread` is `true` without the pool's `allowThreads`. */
  webp(this: Pipeline<NoOutputFormat>, options?: WebpOptions): Pipeline<'webp'> {
    const webp = copyOptions(options)
    const extraThread =
      optional(webp.extraThread, (v) => checkBoolean('webp.extraThread', v)) ??
      (this.#pool.allowThreads && availableParallelism() >= 4)
    this.#checkThreads('webp.extraThread', extraThread)
    this.#output = { format: 'webp', webp: { ...webp, extraThread } }
    this.#encodeThreads = extraThread ? 2 : 1
    return this as unknown as Pipeline<'webp'>
  }

  gif(this: Pipeline<NoOutputFormat>, options?: GifOptions): Pipeline<'gif'> {
    this.#output = { format: 'gif', gif: copyOptions(options) }
    this.#encodeThreads = 1
    return this as unknown as Pipeline<'gif'>
  }

  /**
   * Encodes AVIF using the system's `libavif`. If `libavif` is unavailable, `toBuffer()` rejects
   * with `ERR_UNSUPPORTED_OUTPUT_FORMAT` (see `Pool.outputFormats()`). Throws if `threads` is more
   * than 1 without the pool's `allowThreads`.
   */
  avif(this: Pipeline<NoOutputFormat>, options?: AvifOptions): Pipeline<'avif'> {
    const avif = copyOptions(options)
    // The worker checks the maximum.
    const threads =
      optional(avif.threads, (v) => checkInteger('avif.threads', v, 1)) ??
      (this.#pool.allowThreads
        ? Math.min(4, Math.max(1, Math.floor(availableParallelism() / 2)))
        : 1)
    this.#checkThreads('avif.threads > 1', threads > 1)
    this.#output = { format: 'avif', avif: { ...avif, threads } }
    this.#encodeThreads = threads
    return this as unknown as Pipeline<'avif'>
  }

  /** The worker checks this too, but wasm ignores the thread options. */
  #checkThreads(option: string, threaded: boolean): void {
    if (threaded && !this.#pool.allowThreads) {
      throw invalidOptions(`${option} requires the pool's allowThreads option`)
    }
  }

  /**
   * Processes the image. Requires an output format: call `jpeg()`, `png()`, `webp()`, `gif()`, or
   * `avif()` first. Otherwise, it's a type error, and rejects with `ERR_INVALID_OPTIONS`.
   */
  toBuffer(
    this: Pipeline<OutputFormat>,
    options?: ToBufferOptions & { resolveWithObject?: false },
  ): Promise<Buffer>
  toBuffer(
    this: Pipeline<OutputFormat>,
    options: ToBufferOptions & { resolveWithObject: true },
  ): Promise<{ data: Buffer; info: OutputInfo<Exclude<F, NoOutputFormat>> }>
  async toBuffer(
    this: Pipeline<OutputFormat>,
    options: ToBufferOptions = {},
  ): Promise<Buffer | { data: Buffer; info: OutputInfo }> {
    const { resolveWithObject, signal } = copyOptions(options)
    const transform: Unchecked<TransformOptions> = {
      limits: this.#requestLimits(this.#encodeThreads),
      autoOrient: this.#autoOrient,
      rotate: this.#rotate,
      resize: this.#resize,
      ...this.#output,
    }
    const { data, info } = await this.#run('transform', transform, signal)
    return resolveWithObject ? { data, info } : data
  }

  /**
   * Reads the image header without decoding pixels. Only the limits apply (`limitInputPixels()`,
   * `allowInputFormats()`, `animated()`, `timeoutMs()`, `decodeTimeoutMs()`, `cpuTimeoutMs()`, and
   * the pool's `limitMemoryBytes`), and other operations are ignored.
   */
  async metadata(options: MetadataOptions = {}): Promise<Metadata> {
    const { signal } = copyOptions(options)
    const metadata = await this.#run('metadata', this.#requestLimits(), signal)
    const swap = metadata.orientation >= 5
    return {
      format: metadata.format,
      width: metadata.width,
      height: metadata.height,
      hasAlpha: metadata.hasAlpha,
      orientation: metadata.orientation,
      hasProfile: metadata.hasProfile,
      autoOrient: {
        width: swap ? metadata.height : metadata.width,
        height: swap ? metadata.width : metadata.height,
      },
    }
  }

  async #run<K extends RequestKind>(
    kind: K,
    options: NonNullable<RequestOptions[K]>,
    signal: unknown,
  ): Promise<Extract<Response, { kind: K }>> {
    const disposed = this.#disposed.signal
    const checked = checkSignal(signal)
    const combined = checked === undefined ? disposed : AbortSignal.any([checked, disposed])
    const decodeTimeoutMs = this.#decodeTimeoutMs ?? this.#timeoutMs / 2
    const promise = this.#pool.run(this.#input, kind, options, {
      limitOutputBytes: this.#limitOutputBytes,
      timeoutMs: this.#timeoutMs || undefined,
      decodeTimeoutMs: decodeTimeoutMs || undefined,
      signal: combined,
    })
    this.#pending.add(promise)
    try {
      return await promise
    } finally {
      this.#pending.delete(promise)
    }
  }

  /**
   * Aborts any of the pipeline's images that are still queued or being processed (killing their
   * workers), and resolves once they've stopped. Their promises, and ones for images submitted
   * later, reject with an `AbortError`. Called by `await using pipeline = pool.prepare(input)`. To
   * abort individual images, pass a `signal` to `toBuffer()` or `metadata()`.
   */
  async [Symbol.asyncDispose](): Promise<void> {
    this.#disposed.abort()
    await Promise.allSettled(this.#pending)
  }
}
