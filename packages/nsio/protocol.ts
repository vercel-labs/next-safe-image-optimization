// The worker protocol (see `crates/core/src/protocol.rs`). Requests are built by `encodeRequest()`,
// from `input` and `encodeOptions()`. Responses come from a worker, so they're untrusted, and parsed
// defensively by the pool (`decodeResponse()`, in `worker-pool.ts`), which kills a worker that
// sends a malformed one.
//
// The request options and protocol constants are generated from the Rust code
// (`protocol.generated.ts`, by `pnpm generate:typeshare`).

import type { InputFormat, OutputFormat, OutputInfo } from './index.js'
import * as generated from './protocol.generated.js'
import type { LimitOptions, TransformOptions } from './protocol.generated.js'

export type { LimitOptions, ResizeOptions, TransformOptions } from './protocol.generated.js'
export {
  EXIT_MEMORY_LIMIT,
  EXIT_OUT_OF_MEMORY,
  EXIT_SANDBOX_FAILED,
  EXIT_VERSION_MISMATCH,
} from './protocol.generated.js'

/**
 * Options as the caller passed them. The worker validates them (`crates/core/src/request.rs`), and
 * rejects unknown fields with `ERR_INVALID_OPTIONS`.
 */
export type Unchecked<T> = { [K in keyof T]?: unknown }

/** `Request` in `crates/core/src/request.rs`, which typeshare can't export. Exactly one is set. */
export interface RequestOptions {
  transform?: Unchecked<TransformOptions>
  metadata?: Unchecked<LimitOptions>
  /** Which output formats the worker supports. Sent with an empty input. */
  capabilities?: Record<string, never>
}

export type RequestKind = keyof RequestOptions

export interface RunOptions {
  /** The request's kind, which a successful response must match. */
  kind: RequestKind
  /**
   * The format a successful transform response must have: the request's `format`, which the worker
   * validates.
   */
  outputFormat?: unknown
  /** Wall time, starting when a worker picks up the request. Omit to wait indefinitely. */
  timeoutMs?: number
  /**
   * Like `timeoutMs`, but stops once the worker has decoded the input. Metadata requests never
   * finish decoding, so it applies to the whole request.
   */
  decodeTimeoutMs?: number
  /** A larger response is treated as a crash. */
  maxResponseBytes: number
  /** Removes the request from the queue, or kills the worker processing it. */
  signal?: AbortSignal
}

export interface WorkerError {
  code: string
  message: string
}

/**
 * Exactly one of `response`, `error`, or `aborted` is set. The backend validates the response with
 * `decodeResponse`, and kills the worker if it's malformed.
 */
export interface RunResult {
  response?: Response
  error?: WorkerError
  /** `signal` aborted the request. */
  aborted?: true
}

export interface Backend {
  readonly name: 'native' | 'wasm'
  /** After `close()` or `destroy()`, resolves with `ERR_POOL_CLOSED`. */
  run(input: Uint8Array, options: string, runOptions: RunOptions): Promise<RunResult>
  /** Finishes queued and running requests, then stops every worker. Resolves once they've exited. */
  close(): Promise<void>
  /** Fails queued and running requests with `ERR_POOL_CLOSED`, then like `close()`. */
  destroy(): Promise<void>
}

/**
 * The package's version. The native worker (its first argument) exits with
 * `EXIT_VERSION_MISMATCH` unless it matches its own, and `findWasm` skips wasm packages from other
 * versions.
 */
export const VERSION = (require('../package.json') as { version: string }).version

export function failure(code: string, message: string): WorkerError {
  return { code, message }
}

export const POOL_CLOSED: WorkerError = failure('ERR_POOL_CLOSED', 'the pool is closed')

/** The `TypeError` for invalid options, with a `code` like Node's own validation errors. */
export function invalidOptions(message: string): TypeError & { code: 'ERR_INVALID_OPTIONS' } {
  return Object.assign(new TypeError(message), { code: 'ERR_INVALID_OPTIONS' as const })
}

const FORMATS: readonly InputFormat[] = Object.values(generated.InputFormat)
const OUTPUT_FORMATS: readonly OutputFormat[] = Object.values(generated.OutputFormat)
const ERROR_CODES: readonly `${generated.ErrorCode}`[] = Object.values(generated.ErrorCode)
const AVIF_UNSUPPORTED_REASONS: readonly `${generated.AvifUnsupportedReason}`[] = Object.values(
  generated.AvifUnsupportedReason,
)
const ISOLATIONS: readonly `${generated.Isolation}`[] = Object.values(generated.Isolation)
const THREADS_UNSUPPORTED_REASONS: readonly `${generated.ThreadsUnsupportedReason}`[] =
  Object.values(generated.ThreadsUnsupportedReason)
/** libaom's limit. */
export const MAX_THREADS_PER_IMAGE = 64

/** The most JSON a response may have. The worker truncates long messages to stay well under it. */
export const MAX_JSON_BYTES = 64 * 1024

/**
 * Throws a `TypeError` for values that JSON can't represent, instead of letting `JSON.stringify`
 * turn them into `null` (which means unset) or drop them. `undefined` also means unset.
 */
export function encodeOptions(options: RequestOptions): string {
  return JSON.stringify(options, (key, value: unknown) => {
    if (typeof value === 'number' && !Number.isFinite(value)) {
      throw invalidOptions(`Expected a finite number for ${key} but received ${value}`)
    }
    if (typeof value === 'bigint' || typeof value === 'function' || typeof value === 'symbol') {
      throw invalidOptions(`Expected a JSON value for ${key} but received a ${typeof value}`)
    }
    return value
  })
}

/**
 * `[u64 LE length][input][options JSON][u32 LE length of the JSON]`. The wasm worker skips the
 * length prefix. It's a copy, so that the caller may reuse `input` immediately, and can't change
 * it while it's being sent. Never from Node's shared pool, so its `buffer` can be transferred.
 */
export function encodeRequest(input: Uint8Array, options: string): Buffer {
  const json = Buffer.from(options)
  const length = input.length + json.length + 4
  const frame = Buffer.allocUnsafeSlow(8 + length)
  frame.writeBigUInt64LE(BigInt(length))
  frame.set(input, 8)
  json.copy(frame, 8 + input.length)
  frame.writeUInt32LE(json.length, 8 + input.length + json.length)
  return frame
}

export class InvalidResponseError extends Error {}

export type Response =
  | { kind: 'transform'; data: Buffer; info: OutputInfo }
  | ({ kind: 'metadata' } & generated.MetadataResponse)
  | { kind: 'capabilities'; avif: AvifSupport; sandbox: generated.Sandbox }
  | ({ kind: 'error' } & generated.ErrorResponse)

/** `generated.AvifSupport`, validated. */
export type AvifSupport =
  | { supported: true; version: string; codecs: string; library: string }
  | { supported: false; reason: `${generated.AvifUnsupportedReason}`; message: string }

// Checks for the untrusted JSON. They never include the worker's values in their messages.

function object(value: unknown, name: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new InvalidResponseError(`${name} is not an object`)
  }
  return value as Record<string, unknown>
}

function integer(value: unknown, name: string, min: number, max: number): number {
  if (typeof value !== 'number' || !Number.isInteger(value) || value < min || value > max) {
    throw new InvalidResponseError(`invalid ${name}`)
  }
  return value
}

function string(value: unknown, name: string): string {
  if (typeof value !== 'string') {
    throw new InvalidResponseError(`invalid ${name}`)
  }
  return value
}

function boolean(value: unknown, name: string): boolean {
  if (typeof value !== 'boolean') {
    throw new InvalidResponseError(`invalid ${name}`)
  }
  return value
}

function oneOf<T extends string>(value: unknown, name: string, allowed: readonly T[]): T {
  if (!allowed.includes(value as T)) {
    throw new InvalidResponseError(`invalid ${name}`)
  }
  return value as T
}

const U32_MAX = 0xffffffff

/**
 * Splits the response (without the native worker's length prefix) into its JSON (a
 * `generated.Response`) and data. Throws an `InvalidResponseError` if it's malformed, or if it's
 * neither an error nor a response to a `kind` request.
 */
export function decodeResponse(response: Uint8Array, kind: RequestKind): Response {
  if (response.length < 4) {
    throw new InvalidResponseError(`truncated response (${response.length} bytes)`)
  }
  const jsonLength = new DataView(response.buffer, response.byteOffset, 4).getUint32(0, true)
  if (jsonLength > MAX_JSON_BYTES) {
    throw new InvalidResponseError(`the JSON is ${jsonLength} bytes`)
  }
  const jsonEnd = 4 + jsonLength
  if (jsonEnd > response.length) {
    throw new InvalidResponseError(`truncated response (${response.length} bytes)`)
  }
  let json: unknown
  try {
    json = JSON.parse(
      new TextDecoder('utf-8', { fatal: true }).decode(response.subarray(4, jsonEnd)),
    )
  } catch {
    throw new InvalidResponseError('invalid JSON')
  }
  const { type, meta: untrusted } = object(json, 'the response')
  if (type !== kind && type !== 'error') {
    throw new InvalidResponseError(`invalid response type for a ${kind} request`)
  }
  const meta = object(untrusted, 'meta')
  // Only transforms send data.
  if (type !== 'transform' && jsonEnd !== response.length) {
    throw new InvalidResponseError('unexpected data after the JSON')
  }
  switch (type) {
    case 'transform': {
      const data = Buffer.from(
        response.buffer,
        response.byteOffset + jsonEnd,
        response.length - jsonEnd,
      )
      const info: OutputInfo = {
        format: oneOf(meta.format, 'format', OUTPUT_FORMATS),
        width: integer(meta.width, 'width', 0, U32_MAX),
        height: integer(meta.height, 'height', 0, U32_MAX),
        channels: integer(meta.channels, 'channels', 1, 4),
      }
      return { kind: type, data, info }
    }
    case 'metadata':
      return {
        kind: type,
        format: oneOf(meta.format, 'format', FORMATS),
        width: integer(meta.width, 'width', 0, U32_MAX),
        height: integer(meta.height, 'height', 0, U32_MAX),
        hasAlpha: boolean(meta.hasAlpha, 'hasAlpha'),
        orientation: integer(meta.orientation, 'orientation', 1, 8),
        hasProfile: boolean(meta.hasProfile, 'hasProfile'),
      }
    case 'capabilities': {
      const avif = object(meta.avif, 'avif')
      const sandbox = object(meta.sandbox, 'sandbox')
      const threadsUnsupportedReason =
        sandbox.threadsUnsupportedReason === undefined
          ? undefined
          : oneOf(
              sandbox.threadsUnsupportedReason,
              'sandbox.threadsUnsupportedReason',
              THREADS_UNSUPPORTED_REASONS,
            )
      const maxThreadsPerImage = integer(
        sandbox.maxThreadsPerImage,
        'sandbox.maxThreadsPerImage',
        1,
        MAX_THREADS_PER_IMAGE,
      )
      return {
        kind: type,
        sandbox: {
          isolation: oneOf(sandbox.isolation, 'sandbox.isolation', ISOLATIONS),
          maxThreadsPerImage,
          ...(threadsUnsupportedReason === undefined ? {} : { threadsUnsupportedReason }),
        },
        avif: boolean(avif.supported, 'avif.supported')
          ? {
              supported: true,
              version: string(avif.version, 'avif.version'),
              codecs: string(avif.codecs, 'avif.codecs'),
              library: string(avif.library, 'avif.library'),
            }
          : {
              supported: false,
              reason: oneOf(avif.reason, 'avif.reason', AVIF_UNSUPPORTED_REASONS),
              message: string(avif.message, 'avif.message'),
            },
      }
    }
    case 'error':
      return {
        kind: type,
        code: oneOf(meta.code, 'code', ERROR_CODES),
        message: string(meta.message, 'message'),
      }
    default:
      throw new InvalidResponseError('invalid response type')
  }
}

/** For a malformed response. The backend kills the worker that sent it. */
export function invalidResponse(reason: string): WorkerError {
  return { code: 'ERR_WORKER_CRASHED', message: `the worker sent an invalid response: ${reason}` }
}
