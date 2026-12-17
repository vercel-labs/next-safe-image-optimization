import assert from 'node:assert/strict'
import { execFileSync, spawn, spawnSync } from 'node:child_process'
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { availableParallelism, tmpdir } from 'node:os'
import { join } from 'node:path'
import { describe, test } from 'node:test'
import { fileURLToPath } from 'node:url'

import { Pool, defaultPool } from '../dist/index.js'
import { NativeBackend } from '../dist/native.js'
import { VERSION, encodeOptions, encodeRequest } from '../dist/protocol.js'
import type { RequestKind, RunResult } from '../dist/protocol.js'
import { findWasm } from '../dist/wasm.js'
import {
  assertOutOfMemory,
  assertRejectsWithCode,
  enforcesMemoryLimit,
  fromRaw,
  pattern,
} from './helpers.ts'

const backend = defaultPool().backend

/** `Pool.run` is internal, but lets tests use timeouts shorter than a second. */
interface InternalPool {
  run(
    input: Uint8Array,
    kind: string,
    options: object,
    runOptions: { timeoutMs?: number; decodeTimeoutMs?: number },
  ): Promise<unknown>
}

/** Noise compresses badly, so this takes a while to encode. */
function noise(width: number, height: number) {
  const raw = pattern(width, height)
  for (let i = 0; i < raw.data.length; i++) {
    raw.data[i] = (i * 2654435761) >>> 24
  }
  return raw
}

describe('pool', () => {
  test('options are validated', () => {
    for (const maxWorkers of [0, 1.5, Infinity]) {
      assert.throws(() => new Pool({ maxWorkers }), TypeError)
    }
    new Pool({ maxWorkers: 2 ** 40 })
    for (const idleTimeoutMs of [-1, NaN, '10']) {
      assert.throws(() => new Pool({ idleTimeoutMs: idleTimeoutMs as never }), TypeError)
    }
    for (const idleTimeoutMs of [0, 1.5, 3_000_000_000]) {
      new Pool({ idleTimeoutMs })
    }
    assert.throws(() => new Pool({ forkServer: 'yes' as never }), TypeError)
    assert.throws(() => new Pool({ disableLibAvif: 1 as never }), TypeError)
    for (const replaceWorkerAfter of [-1, 1.5, NaN, '2']) {
      assert.throws(() => new Pool({ replaceWorkerAfter: replaceWorkerAfter as never }), TypeError)
    }
    for (const replaceWorkerAfter of [0, 1, 64]) {
      new Pool({ replaceWorkerAfter })
    }
    for (const ms of [-1, -0.5, NaN, undefined, '10']) {
      assert.throws(
        () =>
          defaultPool()
            .prepare(Buffer.alloc(1))
            .timeoutMs(ms as never),
        TypeError,
      )
      assert.throws(
        () =>
          defaultPool()
            .prepare(Buffer.alloc(1))
            .decodeTimeoutMs(ms as never),
        TypeError,
      )
      assert.throws(
        () =>
          defaultPool()
            .prepare(Buffer.alloc(1))
            .cpuTimeoutMs(ms as never),
        TypeError,
      )
    }
  })

  test('the backend environment variable is validated', (t) => {
    const name = 'NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND'
    const previous = process.env[name]
    t.after(() => {
      if (previous === undefined) {
        delete process.env[name]
      } else {
        process.env[name] = previous
      }
    })
    process.env[name] = 'other'
    assert.throws(() => new Pool(), TypeError)
    process.env[name] = backend
    assert.equal(new Pool().backend, backend)
  })

  test('default timeouts', async () => {
    let received: object | undefined
    const pool = (replaceWorkerAfter: number) => {
      const pool = new Pool({ replaceWorkerAfter })
      ;(pool as unknown as InternalPool).run = (_input, _kind, options, runOptions) => {
        const { timeoutMs, decodeTimeoutMs } = runOptions
        const { cpuTimeoutMs } = options as { cpuTimeoutMs?: number }
        received = { timeoutMs, decodeTimeoutMs, cpuTimeoutMs }
        return Promise.resolve({ width: 1, height: 1, orientation: 1 })
      }
      return pool
    }
    const once = pool(1)
    const timeouts = async (
      configure: (pipeline: ReturnType<Pool['prepare']>) => unknown = () => {},
      from = once,
    ) => {
      const pipeline = from.prepare(new Uint8Array(1))
      configure(pipeline)
      await pipeline.metadata()
      return received
    }
    const expected = (
      timeoutMs: number | undefined,
      decodeTimeoutMs: number | undefined,
      cpuTimeoutMs: number | undefined,
    ) => ({ timeoutMs, decodeTimeoutMs, cpuTimeoutMs })
    assert.deepEqual(await timeouts(), expected(7000, 3500, 7000))
    assert.deepEqual(await timeouts((p) => p.timeoutMs(1000)), expected(1000, 500, 1000))
    assert.deepEqual(await timeouts((p) => p.timeoutMs(0)), expected(undefined, undefined, 0))
    assert.deepEqual(await timeouts((p) => p.decodeTimeoutMs(0)), expected(7000, undefined, 7000))
    assert.deepEqual(
      await timeouts((p) => p.timeoutMs(0).decodeTimeoutMs(100)),
      expected(undefined, 100, 0),
    )
    assert.deepEqual(await timeouts((p) => p.cpuTimeoutMs(0)), expected(7000, 3500, 0))
    // Rounded up, since the worker only accepts integers.
    assert.deepEqual(await timeouts((p) => p.cpuTimeoutMs(1000.5)), expected(7000, 3500, 1001))
    assert.deepEqual(await timeouts((p) => p.cpuTimeoutMs(Infinity)), expected(7000, 3500, 0))
    // Only workers that process one image get a CPU time limit.
    for (const replaceWorkerAfter of [0, 2]) {
      assert.deepEqual(
        await timeouts((p) => p.cpuTimeoutMs(1000), pool(replaceWorkerAfter)),
        expected(7000, 3500, undefined),
      )
    }
  })

  test('very long timeouts never expire', async () => {
    const input = await fromRaw(pattern(8, 8)).png().toBuffer()
    // 0 is no timeout. The others are more than 2 ** 31 - 1 ms, which `setTimeout` would treat as
    // 1ms, and more than a `Duration`.
    for (const ms of [0, 3_000_000_000, Number.MAX_VALUE]) {
      const { info } = await defaultPool()
        .prepare(input)
        .timeoutMs(ms)
        .decodeTimeoutMs(ms)
        .png()
        .toBuffer({ resolveWithObject: true })
      assert.equal(info.width, 8)
    }
  })

  test('very long idle timeouts never expire', async () => {
    const input = await fromRaw(pattern(8, 8)).png().toBuffer()
    const warnings: Error[] = []
    const onWarning = (warning: Error) => warnings.push(warning)
    process.on('warning', onWarning)
    try {
      // `setTimeout` would treat this as 1ms, with a `TimeoutOverflowWarning`. 0 never expires.
      // Workers are only idle if they're reused.
      for (const idleTimeoutMs of [3_000_000_000, 0]) {
        await new Pool({ idleTimeoutMs, replaceWorkerAfter: 0 }).prepare(input).png().toBuffer()
      }
      await new Promise((resolve) => setImmediate(resolve))
    } finally {
      process.off('warning', onWarning)
    }
    assert.deepEqual(
      warnings.filter(({ name }) => name === 'TimeoutOverflowWarning'),
      [],
    )
  })

  test('requests queue for a free worker', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    assert.equal(pool.backend, backend)
    const input = await fromRaw(pattern(64, 64)).png().toBuffer()
    const results = await Promise.all(
      Array.from({ length: 4 }, (_, i) =>
        pool
          .prepare(input)
          .resize({ width: 10 + i })
          .png()
          .toBuffer({ resolveWithObject: true }),
      ),
    )
    results.forEach(({ info }, i) => assert.equal(info.width, 10 + i))
  })

  test('workers can be reused', async () => {
    const input = await fromRaw(pattern(64, 64)).png().toBuffer()
    for (const replaceWorkerAfter of [0, 1, 2]) {
      const pool = new Pool({ maxWorkers: 2, replaceWorkerAfter })
      const results = await Promise.all(
        Array.from({ length: 5 }, (_, i) =>
          pool
            .prepare(input)
            .resize({ width: 10 + i })
            .png()
            .toBuffer({ resolveWithObject: true }),
        ),
      )
      results.forEach(({ info }, i) => assert.equal(info.width, 10 + i))
    }
  })

  test('timeouts kill the worker, and the pool replaces it', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    const input = await fromRaw(noise(2000, 2000)).png({ compressionLevel: 0 }).toBuffer()
    const start = performance.now()
    await assertRejectsWithCode(
      (pool as unknown as InternalPool).run(
        input,
        'transform',
        { format: 'png' },
        { timeoutMs: 1 },
      ),
      'ERR_TIMEOUT',
    )
    assert.ok(performance.now() - start < 2000)
    const { info } = await pool
      .prepare(input)
      .timeoutMs(60_000)
      .resize({ width: 8 })
      .png()
      .toBuffer({ resolveWithObject: true })
    assert.equal(info.width, 8)
  })

  test('decode timeouts kill the worker, and the pool replaces it', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    const input = await fromRaw(noise(2000, 2000)).png({ compressionLevel: 0 }).toBuffer()
    const start = performance.now()
    await assert.rejects(
      (pool as unknown as InternalPool).run(
        input,
        'transform',
        { format: 'png' },
        { timeoutMs: 60_000, decodeTimeoutMs: 1 },
      ),
      { code: 'ERR_TIMEOUT', message: 'decoding took longer than 1ms' },
    )
    assert.ok(performance.now() - start < 2000)
    const { info } = await pool
      .prepare(input)
      .timeoutMs(60_000)
      .decodeTimeoutMs(60_000)
      .resize({ width: 8 })
      .png()
      .toBuffer({ resolveWithObject: true })
    assert.equal(info.width, 8)
    assert.equal((await pool.prepare(input).decodeTimeoutMs(60_000).metadata()).width, 2000)
  })

  // `RLIMIT_CPU`, which only native workers on unix use.
  // Under QEMU, `RLIMIT_CPU` counts the emulator's own CPU time, so a request that should fit in
  // the limit might not.
  const enforcesCpuTime =
    backend === 'native' &&
    (process.platform === 'linux' || process.platform === 'darwin') &&
    process.env.NSIO_TEST_QEMU !== '1'
  test(
    'cpuTimeoutMs is enforced, and the worker is replaced',
    { skip: !enforcesCpuTime },
    async () => {
      // Lossless WebP at the highest effort is slow on noise (about 4s of CPU time for a release
      // build on arm64), well over the 1s rounded-up limit.
      const input = await fromRaw(noise(3000, 3000)).png({ compressionLevel: 0 }).toBuffer()
      const small = await fromRaw(pattern(64, 64)).png().toBuffer()
      for (const forkServer of [true, false]) {
        const pool = new Pool({ maxWorkers: 1, replaceWorkerAfter: 1, forkServer })
        await assert.rejects(
          pool
            .prepare(input)
            .timeoutMs(60_000)
            .cpuTimeoutMs(1)
            .webp({ lossless: true, effort: 6 })
            .toBuffer(),
          // Killed by the OS (`SIGKILL` on Linux), which looks like any other crash.
          { code: 'ERR_WORKER_CRASHED' },
        )
        const { info } = await pool
          .prepare(small)
          .cpuTimeoutMs(1)
          .resize({ width: 8 })
          .png()
          .toBuffer({ resolveWithObject: true })
        assert.equal(info.width, 8)
        await pool.close()
      }
    },
  )

  test('idle workers keep neither themselves nor the process alive', () => {
    const script = `
      const { Pool } = require('./dist/index.js')
      // A 1x1 PNG.
      const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==', 'base64')
      new Pool({ idleTimeoutMs: 0, replaceWorkerAfter: 0 }).prepare(png).png().toBuffer().then(() => console.log('done'))
    `
    const start = performance.now()
    const child = spawnSync(process.execPath, ['-e', script], {
      cwd: fileURLToPath(new URL('..', import.meta.url)),
      timeout: 30_000,
    })
    assert.equal(child.stdout.toString().trim(), 'done', child.stderr.toString())
    assert.equal(child.status, 0)
    assert.ok(performance.now() - start < 20_000)
  })

  test(
    'limitMemoryBytes is enforced, and the worker is replaced',
    { skip: !enforcesMemoryLimit },
    async () => {
      const pool = new Pool({ maxWorkers: 1, limitMemoryBytes: 48 * 1024 * 1024 })
      const unlimited = new Pool({ maxWorkers: 1, limitMemoryBytes: 0 })
      try {
        // 30 MB of pixels, decoded and then encoded. Each buffer is under the limit, so nothing
        // rejects it up front, but the worker runs out of memory.
        const large = await fromRaw(noise(3200, 3200)).png({ compressionLevel: 1 }).toBuffer()
        await assertOutOfMemory(pool.prepare(large).png({ compressionLevel: 0 }).toBuffer())
        const small = await fromRaw(pattern(30, 30)).png().toBuffer()
        await pool.prepare(small).png().toBuffer()
        await unlimited.prepare(large).png({ compressionLevel: 0 }).toBuffer()
      } finally {
        await Promise.all([pool.close(), unlimited.close()])
      }
    },
  )

  test('limitMemoryBytes is validated', () => {
    for (const limitMemoryBytes of [-1, 1.5, NaN, true, false]) {
      assert.throws(() => new Pool({ limitMemoryBytes: limitMemoryBytes as never }), TypeError)
    }
    new Pool({ limitMemoryBytes: 0 })
  })
})

describe('allowThreads', () => {
  test('options are validated', async () => {
    assert.throws(() => new Pool({ allowThreads: 1 as never }), TypeError)
    const prepare = (pool = defaultPool()) => pool.prepare(new Uint8Array(1))
    for (const threads of [0, 1.5, '2']) {
      assert.throws(() => prepare().avif({ threads: threads as never }), TypeError)
    }
    assert.throws(() => prepare().webp({ extraThread: 1 as never }), TypeError)
    // Not without `allowThreads`.
    assert.throws(() => prepare().avif({ threads: 2 }), TypeError)
    assert.throws(() => prepare().webp({ extraThread: true }), TypeError)
    prepare().avif({ threads: 1 })
    prepare().webp({ extraThread: false })
    const threaded = new Pool({ allowThreads: true })
    prepare(threaded).avif({ threads: 64 })
    prepare(threaded).webp({ extraThread: true })
    // The worker checks the maximum.
    await assert.rejects(
      prepare(threaded).avif({ threads: 65 }).toBuffer(),
      (err: Error & { code?: string }) =>
        err instanceof TypeError && err.code === 'ERR_INVALID_OPTIONS',
    )
  })

  test('defaults, and the CPU time limit', async () => {
    let received: { webp?: object; avif?: object; limits?: { cpuTimeoutMs?: number } } = {}
    const pool = (allowThreads: boolean) => {
      const pool = new Pool({ allowThreads, replaceWorkerAfter: 1 })
      ;(pool as unknown as InternalPool).run = (_input, _kind, options) => {
        received = options
        return Promise.resolve({ format: 'webp', width: 1, height: 1, channels: 3 })
      }
      return pool
    }
    const run = async (pipeline: { toBuffer(): Promise<unknown> }) => {
      await pipeline.toBuffer()
      return received
    }
    const cpus = availableParallelism()
    const threads = Math.min(4, Math.max(1, Math.floor(cpus / 2)))
    const extraThread = cpus >= 4

    const on = pool(true)
    const input = new Uint8Array(1)
    let options = await run(on.prepare(input).avif())
    assert.deepEqual(options.avif, { threads })
    assert.equal(options.limits?.cpuTimeoutMs, 7000 * threads)
    options = await run(on.prepare(input).webp())
    assert.deepEqual(options.webp, { extraThread })
    assert.equal(options.limits?.cpuTimeoutMs, extraThread ? 14_000 : 7000)
    options = await run(on.prepare(input).avif({ threads: 3 }).timeoutMs(1000))
    assert.equal(options.limits?.cpuTimeoutMs, 3000)
    options = await run(on.prepare(input).avif({ threads: 3 }).cpuTimeoutMs(1000))
    assert.equal(options.limits?.cpuTimeoutMs, 1000)
    options = await run(on.prepare(input).png())
    assert.equal(options.limits?.cpuTimeoutMs, 7000)

    const off = pool(false)
    options = await run(off.prepare(input).avif())
    assert.deepEqual(options.avif, { threads: 1 })
    assert.equal(options.limits?.cpuTimeoutMs, 7000)
    options = await run(off.prepare(input).webp())
    assert.deepEqual(options.webp, { extraThread: false })
  })

  test('encodes with threads', async () => {
    const input = await fromRaw(noise(128, 128)).png().toBuffer()
    const withAlpha = await fromRaw(pattern(128, 128, 4))
      .png()
      .toBuffer()
    const pools = [new Pool({ allowThreads: true })]
    if (backend === 'native' && process.platform !== 'win32') {
      pools.push(new Pool({ allowThreads: true, forkServer: false }))
    }
    for (const pool of pools) {
      for (const webp of [
        { extraThread: true },
        { extraThread: true, lossless: true, effort: 6, quality: 100 },
      ]) {
        for (const image of [input, withAlpha]) {
          const { info } = await pool
            .prepare(image)
            .webp(webp)
            .toBuffer({ resolveWithObject: true })
          assert.equal(info.format, 'webp')
        }
      }
      if ((await pool.outputFormats()).avif.supported) {
        const { info } = await pool
          .prepare(input)
          .avif({ threads: 4, effort: 9 })
          .toBuffer({ resolveWithObject: true })
        assert.deepEqual([info.format, info.width], ['avif', 128])
      }
      await pool.close()
    }
  })

  test('workers reject threads unless allowed', { skip: backend !== 'native' }, async () => {
    // Bypasses the wrapper's check.
    const pool = new Pool() as unknown as InternalPool
    const input = await fromRaw(pattern(8, 8)).png().toBuffer()
    await assert.rejects(
      pool.run(input, 'transform', { format: 'webp', webp: { extraThread: true } }, {}),
      /webp.extraThread requires the pool's allowThreads option/,
    )
  })
})

describe('shutdown', () => {
  const small = () => fromRaw(pattern(64, 64)).png().toBuffer()

  test('close() finishes submitted images, then rejects new ones', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    const input = await small()
    // The second one is queued.
    const submitted = [
      pool.prepare(input).resize({ width: 10 }).png().toBuffer(),
      pool.prepare(input).resize({ width: 11 }).png().toBuffer(),
    ]
    const closed = pool.close()
    assert.equal(pool.close(), closed)
    await assertRejectsWithCode(pool.prepare(input).png().toBuffer(), 'ERR_POOL_CLOSED')
    await Promise.all([...submitted, closed])
  })

  test('destroy() rejects submitted images', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    const input = await fromRaw(noise(2000, 2000)).png({ compressionLevel: 0 }).toBuffer()
    const submitted = [
      pool.prepare(input).png().toBuffer(),
      pool.prepare(input).png().toBuffer(),
    ].map((promise) => assertRejectsWithCode(promise, 'ERR_POOL_CLOSED'))
    await Promise.all([pool.destroy(), ...submitted])
    await assertRejectsWithCode(pool.prepare(input).png().toBuffer(), 'ERR_POOL_CLOSED')
  })

  test('destroy() after close() stops waiting', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    const input = await fromRaw(noise(2000, 2000)).png({ compressionLevel: 0 }).toBuffer()
    const submitted = assertRejectsWithCode(pool.prepare(input).png().toBuffer(), 'ERR_POOL_CLOSED')
    const closed = pool.close()
    await Promise.all([pool.destroy(), closed, submitted])
  })

  test('an unused pool closes', async () => {
    await new Pool().close()
    await new Pool().destroy()
  })

  test('Symbol.asyncDispose closes the pool', async () => {
    const pool = new Pool()
    await pool
      .prepare(await small())
      .png()
      .toBuffer()
    await pool[Symbol.asyncDispose]()
    await assertRejectsWithCode(
      pool
        .prepare(await small())
        .png()
        .toBuffer(),
      'ERR_POOL_CLOSED',
    )
  })
})

describe('abort', () => {
  const small = () => fromRaw(pattern(64, 64)).png().toBuffer()
  /** Takes long enough to abort while it's being processed. */
  const slow = () => fromRaw(noise(3000, 3000)).png({ compressionLevel: 0 }).toBuffer()

  test('an aborted signal rejects with its reason', async () => {
    const reason = new Error('stop')
    const input = await small()
    await assert.rejects(
      defaultPool()
        .prepare(input)
        .png()
        .toBuffer({ signal: AbortSignal.abort(reason) }),
      (error) => error === reason,
    )
    await assert.rejects(
      defaultPool()
        .prepare(input)
        .metadata({ signal: AbortSignal.abort(reason) }),
      (error) => error === reason,
    )
  })

  test('signal is validated', async () => {
    await assert.rejects(
      defaultPool()
        .prepare(await small())
        .png()
        .toBuffer({ signal: 'abort' as never }),
      { code: 'ERR_INVALID_OPTIONS' },
    )
  })

  test('aborting kills the worker processing the image, and the pool replaces it', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    const controller = new AbortController()
    const aborted = assert.rejects(
      pool
        .prepare(await slow())
        .png()
        .toBuffer({ signal: controller.signal }),
      { name: 'AbortError' },
    )
    setTimeout(() => controller.abort(), 20)
    await aborted
    await pool
      .prepare(await small())
      .png()
      .toBuffer()
  })

  test('aborting removes a queued image', async () => {
    const pool = new Pool({ maxWorkers: 1 })
    const input = await small()
    const controller = new AbortController()
    const first = pool.prepare(input).png().toBuffer()
    const second = assert.rejects(
      pool.prepare(input).png().toBuffer({ signal: controller.signal }),
      {
        name: 'AbortError',
      },
    )
    controller.abort()
    await Promise.all([first, second])
  })

  test('disposing a pipeline aborts its images', async () => {
    const pipeline = defaultPool()
      .prepare(await slow())
      .png()
    const aborted = assert.rejects(pipeline.toBuffer(), { name: 'AbortError' })
    await pipeline[Symbol.asyncDispose]()
    await aborted
    await assert.rejects(pipeline.toBuffer(), { name: 'AbortError' })
  })
})

test(
  'ERR_BACKEND_UNAVAILABLE',
  { skip: findWasm() !== undefined && 'the wasm module is installed' },
  (t) => {
    const name = 'NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND'
    const previous = process.env[name]
    t.after(() => {
      if (previous === undefined) {
        delete process.env[name]
      } else {
        process.env[name] = previous
      }
    })
    process.env[name] = 'wasm'
    assert.throws(() => new Pool(), {
      name: 'SafeImageOptimizationError',
      code: 'ERR_BACKEND_UNAVAILABLE',
    })
  },
)

test("wasm packages must match the package's version", (t) => {
  /**
   * `findWasm()` and `new Pool()`'s error with the wasm backend, in a process where `packages`
   * (names without the `@next/safe-image-optimization-` prefix, and their versions) are installed
   * on `NODE_PATH`. Their entry points export a path, like the real ones, or throw if they're from
   * another version, which `findWasm()` shouldn't require.
   */
  function find(packages: Record<string, string>) {
    const dir = mkdtempSync(join(tmpdir(), 'nsio-test-'))
    for (const [name, version] of Object.entries(packages)) {
      const packageDir = join(dir, '@next', `safe-image-optimization-${name}`)
      mkdirSync(packageDir, { recursive: true })
      writeFileSync(
        join(packageDir, 'package.json'),
        JSON.stringify({ name: `@next/safe-image-optimization-${name}`, version }),
      )
      writeFileSync(
        join(packageDir, 'index.js'),
        version === VERSION
          ? `module.exports = ${JSON.stringify(name)}`
          : `throw new Error('required ${name}')`,
      )
    }
    const script = `
      const { Pool } = require('./dist/index.js')
      const { findWasm } = require('./dist/wasm.js')
      let error
      try {
        new Pool()
      } catch ({ code, message }) {
        error = { code, message }
      }
      console.log(JSON.stringify({ found: findWasm(), error }))
    `
    const {
      NEXT_SAFE_IMAGE_OPTIMIZATION_WASM_PATH: _wasmPath,
      NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND: _backend,
      ...env
    } = process.env
    const child = spawnSync(process.execPath, ['-e', script], {
      cwd: fileURLToPath(new URL('..', import.meta.url)),
      env: { ...env, NODE_PATH: dir, NEXT_SAFE_IMAGE_OPTIMIZATION_BACKEND: 'wasm' },
    })
    assert.equal(child.status, 0, child.stderr.toString())
    return JSON.parse(child.stdout.toString()) as {
      found?: { path: string } | { mismatched: string }
      error?: { code: string; message: string }
    }
  }
  if (find({}).found !== undefined) {
    t.skip('a wasm package is installed')
    return
  }
  const other = `${VERSION}-other`
  const mismatched = find({ wasm32: other })
  assert.deepEqual(mismatched.found, {
    mismatched: `@next/safe-image-optimization-wasm32@${other}`,
  })
  assert.equal(mismatched.error?.code, 'ERR_BACKEND_UNAVAILABLE')
  assert.match(mismatched.error?.message ?? '', new RegExp(`-wasm32@${other} doesn't match`))
  // A copy from another version is skipped.
  assert.deepEqual(find({ 'freebsd-wasm': other, wasm32: VERSION }), { found: { path: 'wasm32' } })
})

// Workers are forked from a fork server, except on Windows. These tests inspect idle workers, so
// they reuse them.
describe('fork server', { skip: backend !== 'native' || process.platform === 'win32' }, () => {
  function processes() {
    return execFileSync('ps', ['-A', '-o', 'pid=,ppid=,args='])
      .toString()
      .trim()
      .split('\n')
      .map((line) => {
        const [, pid, ppid, args] = line.match(/^\s*(\d+)\s+(\d+)\s+(.*)$/)!
        return { pid: Number(pid), ppid: Number(ppid), args }
      })
  }
  function servers() {
    return processes().filter(
      ({ ppid, args }) => ppid === process.pid && args.includes('--fork-server'),
    )
  }

  test('workers are forked from a fork server', async () => {
    const before = new Set(servers().map(({ pid }) => pid))
    const pool = new Pool({ maxWorkers: 2, replaceWorkerAfter: 0 })
    const input = await fromRaw(pattern(64, 64)).png().toBuffer()
    await Promise.all([pool.prepare(input).png().toBuffer(), pool.prepare(input).png().toBuffer()])
    const all = processes()
    const added = servers().filter(({ pid }) => !before.has(pid))
    assert.equal(added.length, 1)
    assert.ok(all.some(({ ppid }) => ppid === added[0]!.pid))
    // Nothing else is spawned directly.
    assert.ok(
      !all.some(
        ({ ppid, args }) =>
          ppid === process.pid &&
          args.includes('safe-image-optimization-worker') &&
          !args.includes('--fork-server'),
      ),
    )
  })

  test('the pool replaces a fork server that exits', async () => {
    const before = new Set(servers().map(({ pid }) => pid))
    const pool = new Pool({ maxWorkers: 1, replaceWorkerAfter: 0 })
    const input = await fromRaw(pattern(64, 64)).png().toBuffer()
    await pool.prepare(input).png().toBuffer()
    const [server] = servers().filter(({ pid }) => !before.has(pid))
    for (const { pid } of processes().filter(({ ppid }) => ppid === server!.pid)) {
      process.kill(pid, 'SIGKILL')
    }
    process.kill(server!.pid, 'SIGKILL')
    // The idle worker is gone too, which the pool may not have noticed yet.
    await pool
      .prepare(input)
      .png()
      .toBuffer()
      .catch((error: { code?: string }) => assert.equal(error.code, 'ERR_WORKER_CRASHED'))
    await pool.prepare(input).png().toBuffer()
    const replaced = servers().filter(({ pid }) => !before.has(pid) && pid !== server!.pid)
    assert.equal(replaced.length, 1)
  })

  test('close() stops the workers and the fork server', async () => {
    const before = new Set(servers().map(({ pid }) => pid))
    const pool = new Pool({ maxWorkers: 2, replaceWorkerAfter: 0 })
    const input = await fromRaw(pattern(64, 64)).png().toBuffer()
    await Promise.all([pool.prepare(input).png().toBuffer(), pool.prepare(input).png().toBuffer()])
    const [server] = servers().filter(({ pid }) => !before.has(pid))
    assert.equal(processes().filter(({ ppid }) => ppid === server!.pid).length, 2)
    await pool.close()
    assert.ok(!processes().some(({ pid, ppid }) => pid === server!.pid || ppid === server!.pid))
  })

  // Last, because the first test checks that nothing is spawned directly.
  test('forkServer: false spawns each worker', async () => {
    const spawned = () =>
      processes().filter(
        ({ ppid, args }) => ppid === process.pid && args.includes('safe-image-optimization-worker'),
      )
    const before = new Set(spawned().map(({ pid }) => pid))
    const pool = new Pool({ maxWorkers: 2, forkServer: false, replaceWorkerAfter: 0 })
    const input = await fromRaw(pattern(64, 64)).png().toBuffer()
    await Promise.all([pool.prepare(input).png().toBuffer(), pool.prepare(input).png().toBuffer()])
    const added = spawned().filter(({ pid }) => !before.has(pid))
    assert.equal(added.length, 2)
    assert.ok(added.every(({ args }) => !args.includes('--fork-server')))
  })
})

describe(
  'worker sandbox',
  {
    // QEMU's user mode emulation (CI's riscv64 tests) doesn't support seccomp.
    skip:
      backend !== 'native' || process.platform !== 'linux' || process.env.NSIO_TEST_QEMU === '1',
  },
  () => {
    // The worker installs its seccomp filters after reading its first request, so that it can apply
    // the request's CPU time limit first.
    test('the CPU time limit and seccomp are on while the worker handles a request', async () => {
      const input = await fromRaw(noise(3000, 3000)).png({ compressionLevel: 0 }).toBuffer()
      const child = spawn(
        process.env.NEXT_SAFE_IMAGE_OPTIMIZATION_WORKER_PATH!,
        [VERSION, String(process.pid), '0'],
        { stdio: ['pipe', 'pipe', 'inherit'] },
      )
      try {
        const options = encodeOptions({
          transform: {
            limits: { cpuTimeoutMs: 60_000 },
            format: 'webp',
            webp: { lossless: true, effort: 6 },
          },
        })
        child.stdin.write(encodeRequest(input, options))
        // An empty frame once the input is decoded, and then several seconds of encoding.
        await new Promise<void>((resolve, reject) => {
          child.stdout.once('data', () => resolve())
          child.once('exit', (code, signal) => reject(new Error(`exited with ${code ?? signal}`)))
        })
        const status = readFileSync(`/proc/${child.pid}/status`, 'utf8')
        assert.match(status, /^Seccomp:\s+2$/m)
        const limits = readFileSync(`/proc/${child.pid}/limits`, 'utf8')
        const [, soft, hard] = limits.match(/^Max cpu time\s+(\d+)\s+(\d+)\s+seconds/m)!
        assert.equal(soft, '60', limits)
        assert.equal(hard, soft)
      } finally {
        child.kill('SIGKILL')
      }
    })
  },
)

// The native backend's handling of misbehaving workers, with shell scripts standing in for the
// worker binary (or the fork server, which they fail to start).
describe(
  'native worker failures',
  { skip: backend !== 'native' || process.platform === 'win32' },
  () => {
    const dir = mkdtempSync(join(tmpdir(), 'nsio-test-'))
    let count = 0
    function worker(script: string): string {
      const path = join(dir, `worker-${count++}.sh`)
      writeFileSync(path, `#!/bin/sh\n${script}\n`)
      chmodSync(path, 0o755)
      return path
    }
    function nativeBackend(
      workerPath: string,
      forkServer = false,
      replaceWorkerAfter = 1,
    ): NativeBackend {
      return new NativeBackend({
        workerPath,
        maxWorkers: 1,
        idleTimeoutMs: 1000,
        replaceWorkerAfter,
        memoryLimit: 0,
        forkServer,
      })
    }
    function run(
      workerPath: string,
      timeoutMs?: number,
      forkServer = false,
      pool = nativeBackend(workerPath, forkServer),
    ): Promise<RunResult> {
      return pool.run(Buffer.alloc(16), '{}', {
        kind: 'transform',
        outputFormat: 'png',
        timeoutMs,
        maxResponseBytes: 1024,
      })
    }
    async function assertFails(result: Promise<RunResult>, code: string, message?: string) {
      const { response, error } = await result
      assert.equal(response, undefined)
      assert.equal(error?.code, code, JSON.stringify(error))
      if (message !== undefined) {
        assert.equal(error?.message, message)
      }
    }
    function printf(bytes: Uint8Array): string {
      const octal = Array.from(bytes, (byte) => `\\${byte.toString(8).padStart(3, '0')}`)
      return `printf '${octal.join('')}'`
    }
    /** A command that writes the `decoded` event (`DECODED_FRAME`). */
    const decoded = printf(Buffer.alloc(8))
    /**
     * A command that writes the `decoded` event (unless `decoded` is false), and a transform
     * response, except its `length` bytes of data.
     */
    function respond(length: number, { decoded = true } = {}): string {
      const json = Buffer.from(
        '{"type":"transform","meta":{"format":"png","width":1,"height":1,"channels":3}}',
      )
      const header = Buffer.alloc(12)
      header.writeBigUInt64LE(BigInt(4 + json.length + length))
      header.writeUInt32LE(json.length, 8)
      return printf(Buffer.concat([Buffer.alloc(decoded ? 8 : 0), header, json]))
    }
    function data({ response, error }: RunResult): string {
      assert.ok(response?.kind === 'transform', JSON.stringify(error))
      return response.data.toString()
    }

    test('responses are passed through', async () => {
      assert.equal(data(await run(worker(`${respond(3)}; printf abc; exec sleep 10`))), 'abc')
    })

    test('exit codes', async () => {
      await assertFails(run(worker('exit 86')), 'ERR_LIMIT_EXCEEDED_MEMORY')
      await assertFails(run(worker('exit 87')), 'ERR_WORKER_SPAWN')
      await assertFails(run(worker('exit 88')), 'ERR_WORKER_SPAWN')
      await assertFails(run(worker('exit 1')), 'ERR_WORKER_CRASHED')
      await assertFails(run(worker('kill -9 $$')), 'ERR_WORKER_CRASHED')
    })

    test('a missing worker binary', async () => {
      await assertFails(run(join(dir, 'missing')), 'ERR_WORKER_SPAWN')
      await assertFails(run(join(dir, 'missing'), undefined, true), 'ERR_WORKER_SPAWN')
    })

    test('a fork server that fails to start', async () => {
      const fork = (script: string) => run(worker(script), undefined, true)
      await assertFails(fork('exit 86'), 'ERR_LIMIT_EXCEEDED_MEMORY')
      await assertFails(fork('exit 87'), 'ERR_WORKER_SPAWN')
      await assertFails(fork('exit 88'), 'ERR_WORKER_SPAWN')
      await assertFails(fork('exit 0'), 'ERR_WORKER_CRASHED')
      await assertFails(fork('kill -9 $$'), 'ERR_WORKER_CRASHED')
      // Close the IPC channel but keep running. Redirecting on `exec sleep` leaves a duplicate
      // of fd 3 open in macOS's shell, so close it in a separate command.
      await assertFails(fork('exec 3<&-; exec sleep 10'), 'ERR_WORKER_CRASHED')
    })

    /** Responds to each request (30 bytes, from `run`) with how many it's handled. */
    function counter(): string {
      return worker(
        `n=0; while [ "$(head -c 30 | wc -c)" -eq 30 ]; do n=$((n + 1)); ${respond(1)}; printf %s "$n"; done`,
      )
    }

    test('workers are replaced after replaceWorkerAfter responses', async () => {
      const path = counter()
      for (const [max, expected] of [
        [1, '1111'],
        [2, '1212'],
        [0, '1234'],
      ] as const) {
        const pool = nativeBackend(path, false, max)
        let responses = ''
        for (let i = 0; i < 4; i++) {
          responses += data(await run(path, undefined, false, pool))
        }
        assert.equal(responses, expected, `replaceWorkerAfter: ${max}`)
      }
    })

    test('a worker that sends an invalid response is replaced', async () => {
      // A transform response to a metadata request.
      const path = counter()
      const pool = nativeBackend(path, false, 0)
      await assertFails(
        pool.run(Buffer.alloc(16), '{}', { kind: 'metadata', maxResponseBytes: 1024 }),
        'ERR_WORKER_CRASHED',
      )
      assert.equal(data(await run(path, undefined, false, pool)), '1')

      // Malformed JSON, only in the first response (from any worker).
      const marker = join(dir, 'malformed-marker')
      const malformed = worker(
        `n=0; while [ "$(head -c 30 | wc -c)" -eq 30 ]; do n=$((n + 1)); ` +
          String.raw`if [ -e ${marker} ]; then ${respond(1)}; printf %s "$n"; else touch ${marker}; printf '\005\0\0\0\0\0\0\0\001\0\0\0{'; fi; done`,
      )
      const malformedPool = nativeBackend(malformed, false, 0)
      await assertFails(run(malformed, undefined, false, malformedPool), 'ERR_WORKER_CRASHED')
      assert.equal(data(await run(malformed, undefined, false, malformedPool)), '1')

      // PNG output for a JPEG request.
      await assertFails(
        pool.run(Buffer.alloc(16), '{}', {
          kind: 'transform',
          outputFormat: 'jpeg',
          maxResponseBytes: 1024,
        }),
        'ERR_WORKER_CRASHED',
        'the worker sent an invalid response: png output, but the request was for another format',
      )
      assert.equal(data(await run(path, undefined, false, pool)), '1')
    })

    // `close()` only resolves once the worker has exited, which would take 10s if it wasn't killed.
    test('aborting kills the worker', async () => {
      const pool = nativeBackend(worker('exec sleep 10'))
      const controller = new AbortController()
      const start = performance.now()
      const result = pool.run(Buffer.alloc(16), '{}', {
        kind: 'transform',
        maxResponseBytes: 1024,
        signal: controller.signal,
      })
      setTimeout(() => controller.abort(), 100)
      assert.deepEqual(await result, { aborted: true })
      await pool.close()
      assert.ok(performance.now() - start < 5000)
    })

    test('destroy() kills busy workers', async () => {
      const pool = nativeBackend(worker('exec sleep 10'))
      const start = performance.now()
      const result = pool.run(Buffer.alloc(16), '{}', { kind: 'transform', maxResponseBytes: 1024 })
      await new Promise((resolve) => setTimeout(resolve, 100))
      await pool.destroy()
      assert.equal((await result).error?.code, 'ERR_POOL_CLOSED')
      assert.ok(performance.now() - start < 5000)
    })

    test('a worker that never responds is killed', async () => {
      const start = performance.now()
      await assertFails(run(worker('exec sleep 10'), 100), 'ERR_TIMEOUT')
      assert.ok(performance.now() - start < 5000)
    })

    test('the decode timeout stops once the worker has decoded the input', async () => {
      // Scripts that report `decoded` get a long decode timeout, so that a slow shell startup (like
      // on CI's macOS runners) can't run it out first.
      const decodeTimeout = (
        script: string,
        {
          kind = 'transform',
          timeoutMs = 10_000,
          decodeTimeoutMs = 100,
        }: {
          kind?: RequestKind
          timeoutMs?: number
          decodeTimeoutMs?: number
        } = {},
      ) =>
        nativeBackend(worker(script)).run(Buffer.alloc(16), '{}', {
          kind,
          outputFormat: 'png',
          timeoutMs,
          decodeTimeoutMs,
          maxResponseBytes: 1024,
        })
      await assertFails(
        decodeTimeout('exec sleep 10'),
        'ERR_TIMEOUT',
        'decoding took longer than 100ms',
      )
      // Metadata requests never finish decoding.
      await assertFails(
        decodeTimeout(`${decoded}; exec sleep 10`, { kind: 'metadata', decodeTimeoutMs: 5000 }),
        'ERR_WORKER_CRASHED',
      )
      await assertFails(
        decodeTimeout('exec sleep 10', { kind: 'metadata' }),
        'ERR_TIMEOUT',
        'decoding took longer than 100ms',
      )
      // Responds after the decode timeout would have run out.
      const slow = `${decoded}; sleep 1.5; ${respond(3, { decoded: false })}; printf abc; exec sleep 10`
      assert.equal(data(await decodeTimeout(slow, { decodeTimeoutMs: 1000 })), 'abc')
      await assertFails(
        decodeTimeout(`${decoded}; exec sleep 10`, { timeoutMs: 1500, decodeTimeoutMs: 1000 }),
        'ERR_TIMEOUT',
        'processing took longer than 1500ms',
      )
    })

    test('a worker that sends a transform response without exactly one decoded event is replaced', async () => {
      for (const script of [
        `${respond(3, { decoded: false })}; printf abc; exec sleep 10`,
        `${decoded}; ${respond(3)}; printf abc; exec sleep 10`,
      ]) {
        await assertFails(run(worker(script)), 'ERR_WORKER_CRASHED')
      }
    })

    test('oversized and truncated responses', async () => {
      const huge = String.raw`printf '\377\377\377\377\377\377\377\377'; exec sleep 10`
      await assertFails(run(worker(huge)), 'ERR_WORKER_CRASHED')
      await assertFails(run(worker(String.raw`printf '\003\0\0\0\0\0\0\0a'`)), 'ERR_WORKER_CRASHED')
      await assertFails(
        run(worker(String.raw`printf '\001\0\0\0\0\0\0\0ab'; exec sleep 10`)),
        'ERR_WORKER_CRASHED',
      )
    })

    test('the worker gets an empty environment', async () => {
      process.env.NSIO_TEST_SECRET = 'secret'
      try {
        const script = `env | grep -q NSIO_TEST_SECRET && v=y || v=n; ${respond(1)}; printf %s "$v"; exec sleep 10`
        assert.equal(data(await run(worker(script))), 'n')
      } finally {
        delete process.env.NSIO_TEST_SECRET
      }
    })
  },
)
