import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { describe, test } from 'node:test'

import { Pool, defaultPool } from '../dist/index.js'
import type { OutputFormats } from '../dist/index.js'
import {
  assertRejectsWithCode,
  assertSimilar,
  formatOf,
  fromRaw,
  meanAbsDiff,
  pattern,
  sharp,
  toRaw,
} from './helpers.ts'

const pool = defaultPool()
const backend = pool.backend
const formats = (await pool.capabilities()).outputFormats
const avif = formats.avif
// CI installs libavif, so that these tests can't silently skip there.
if (process.env.NSIO_TEST_REQUIRE_AVIF === '1') {
  assert.equal(avif.supported, true, avif.supported ? '' : avif.message)
}

/** Sets environment variables until the test ends. */
function setEnv(t: { after(fn: () => void): void }, vars: Record<string, string>) {
  for (const [name, value] of Object.entries(vars)) {
    const previous = process.env[name]
    t.after(() => {
      if (previous === undefined) {
        delete process.env[name]
      } else {
        process.env[name] = previous
      }
    })
    process.env[name] = value
  }
}

/** From the first (the color item's) `av1C` box, which sharp's `metadata()` doesn't report. */
function chromaSubsamplingOf(avif: Buffer): string {
  const box = avif.indexOf('av1C')
  assert.ok(box !== -1, 'no av1C box')
  // After the marker and version byte, and the profile and level byte.
  const flags = avif[box + 6]
  if (flags & 0x10) {
    return '4:0:0'
  }
  const x = flags & 0x08
  const y = flags & 0x04
  return x && y ? '4:2:0' : x ? '4:2:2' : '4:4:4'
}

async function avifSupport(pool: Pool): Promise<OutputFormats['avif']> {
  try {
    return (await pool.capabilities()).outputFormats.avif
  } finally {
    await pool.close()
  }
}

describe('capabilities().outputFormats', () => {
  test('lists every output format', async () => {
    for (const format of ['jpeg', 'png', 'webp', 'gif'] as const) {
      assert.deepEqual(formats[format], { supported: true })
    }
    if (avif.supported) {
      assert.match(avif.library!.version, /^1\./)
      assert.match(avif.library!.codecs!, /aom/)
      assert.ok(avif.library!.file)
    } else {
      assert.ok(avif.message)
      if (backend === 'wasm') {
        assert.equal(avif.reason, 'UNSUPPORTED_PLATFORM')
      }
    }
  })

  test('without the fork server', { skip: backend === 'wasm' }, async () => {
    assert.deepEqual(await avifSupport(new Pool({ forkServer: false })), avif)
  })

  test('libavif can be disabled', { skip: backend === 'wasm' }, async (t) => {
    setEnv(t, { NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF: '1' })
    const support = await avifSupport(new Pool())
    assert.equal(support.supported, false)
    assert.equal(support.supported || support.reason, 'DISABLED')
  })

  test('disableLibAvif', { skip: backend === 'wasm' }, async () => {
    const support = await avifSupport(new Pool({ disableLibAvif: true }))
    assert.equal(support.supported || support.reason, 'DISABLED')
    assert.deepEqual(await avifSupport(new Pool({ disableLibAvif: false })), avif)
  })

  test('libavif path', { skip: backend === 'wasm' }, async (t) => {
    setEnv(t, { NEXT_SAFE_IMAGE_OPTIMIZATION_LIBAVIF_PATH: '/nonexistent/libavif.so.16' })
    const support = await avifSupport(new Pool())
    assert.equal(support.supported, false)
    if (!support.supported && support.reason !== 'UNSUPPORTED_PLATFORM') {
      assert.equal(support.reason, 'NOT_FOUND')
      assert.match(support.message, /[\\/]nonexistent[\\/]libavif\.so\.16/)
    }
  })

  test(
    'a library that is not libavif',
    { skip: backend === 'wasm' || process.platform !== 'linux' },
    async (t) => {
      // This process's libc, which the worker can load, but doesn't have libavif's functions.
      const libc = readFileSync('/proc/self/maps', 'utf8').match(/\s(\/\S*\/libc\.so\.6)$/m)?.[1]
      if (libc === undefined) {
        t.skip('no glibc')
        return
      }
      setEnv(t, { NEXT_SAFE_IMAGE_OPTIMIZATION_LIBAVIF_PATH: libc })
      const support = await avifSupport(new Pool())
      if (!support.supported && support.reason !== 'UNSUPPORTED_PLATFORM') {
        assert.equal(support.reason, 'MISSING_SYMBOL')
        assert.match(support.message, /avifVersion/)
      }
    },
  )
})

describe('avif output', { skip: !avif.supported }, () => {
  const rgb = pattern(97, 65)
  const rgba = pattern(97, 65, 4)

  for (const [name, raw, channels] of [
    ['rgb', rgb, 3],
    ['rgba', rgba, 4],
  ] as const) {
    test(`${name}, like sharp`, async () => {
      const input = await fromRaw(raw).png().toBuffer()
      const { data, info } = await pool.prepare(input).avif().toBuffer({ resolveWithObject: true })
      assert.equal(formatOf(data), 'avif')
      assert.deepEqual(info, { format: 'avif', width: 97, height: 65, channels })
      const meta = await sharp(data).metadata()
      assert.deepEqual([meta.width, meta.height, meta.hasAlpha], [97, 65, channels === 4])
      // The defaults are sharp's (quality 50, 4:4:4), so both are about as close to the input.
      const expected = await sharp(input).avif().toBuffer()
      await assertSimilar(data, input, 6, channels)
      await assertSimilar(data, expected, 6, channels)
      // Also decodes with our own decoder.
      const back = await pool.prepare(data).png().toBuffer()
      await assertSimilar(back, input, 6, channels)
    })
  }

  test('grayscale is 4:0:0', async () => {
    const input = await fromRaw(rgb).toColourspace('b-w').png().toBuffer()
    const { data, info } = await pool.prepare(input).avif().toBuffer({ resolveWithObject: true })
    assert.equal(info.channels, 1)
    assert.equal(chromaSubsamplingOf(data), '4:0:0')
    await assertSimilar(data, input, 4)
  })

  test('chroma subsampling', async () => {
    const input = await fromRaw(rgb).png().toBuffer()
    for (const chromaSubsampling of ['4:2:0', '4:4:4'] as const) {
      const data = await pool.prepare(input).avif({ quality: 90, chromaSubsampling }).toBuffer()
      assert.equal(chromaSubsamplingOf(data), chromaSubsampling)
      await assertSimilar(data, input, 6)
    }
  })

  test('lossless', async () => {
    for (const raw of [rgb, rgba]) {
      const input = await fromRaw(raw).png().toBuffer()
      const data = await pool.prepare(input).avif({ lossless: true }).toBuffer()
      const channels = raw.channels as 3 | 4
      assert.equal(meanAbsDiff(await toRaw(data, channels), await toRaw(input, channels)), 0)
    }
  })

  test('quality and effort', async () => {
    const input = await fromRaw(rgb).png().toBuffer()
    const low = await pool.prepare(input).avif({ quality: 10, effort: 0 }).toBuffer()
    const high = await pool.prepare(input).avif({ quality: 95, effort: 9 }).toBuffer()
    assert.ok(low.length < high.length, `${low.length} >= ${high.length}`)
    await assertSimilar(high, input, 3)
  })

  // On Linux, each of libaom's threads (and each one exiting) waits for the fork server's approval,
  // so encoding fails if that doesn't work. Each worker encodes several images with alpha, so
  // libaom starts threads for each image's color and alpha encoders, one after the other, which
  // only fits in the limit if exited threads are counted.
  for (const forkServer of [true, false]) {
    test(
      `maxThreadsPerImage${forkServer ? '' : ' without the fork server'}`,
      { skip: backend === 'wasm' },
      async () => {
        const raw = pattern(640, 480, 4)
        const input = await fromRaw(raw).png().toBuffer()
        const encode = async (maxThreadsPerImage: number) => {
          await using threaded = new Pool({
            maxThreadsPerImage,
            maxWorkers: 1,
            replaceWorkerAfter: 3,
            forkServer,
          })
          const { sandbox } = await threaded.capabilities()
          const images = await Promise.all(
            [0, 1, 2].map(() => threaded.prepare(input).avif({ effort: 6 }).toBuffer()),
          )
          return { sandbox, images }
        }
        const [one, two, four] = [await encode(1), await encode(2), await encode(4)]
        const linux = process.platform === 'linux'
        const supported = !linux || (forkServer && process.env.NSIO_TEST_QEMU !== '1')
        assert.equal(
          two.sandbox.threadsUnsupportedReason,
          supported ? undefined : linux && forkServer ? 'UNSUPPORTED_KERNEL' : 'NO_FORK_SERVER',
        )
        assert.equal(one.sandbox.maxThreadsPerImage, 1)
        assert.equal(two.sandbox.maxThreadsPerImage, supported ? 2 : 1)
        assert.equal(four.sandbox.maxThreadsPerImage, supported ? 4 : 1)
        for (const data of [...one.images, ...two.images, ...four.images]) {
          await assertSimilar(data, input, 6, 4)
        }
        for (const data of [...two.images, ...four.images]) {
          // libaom's output only depends on whether it's multi-threaded.
          assert.deepEqual(data, supported ? two.images[0] : one.images[0])
        }
        if (supported) {
          // So this fails if workers silently used one thread.
          assert.notDeepEqual(two.images[0], one.images[0], 'the same as with one thread')
        }
      },
    )
  }

  test('invalid options', async () => {
    const input = await fromRaw(rgb).png().toBuffer()
    for (const options of [
      { quality: 0 },
      { effort: 10 },
      { chromaSubsampling: '4:2:2' },
      { bitdepth: 10 },
    ]) {
      await assert.rejects(
        // @ts-expect-error -- invalid on purpose
        pool.prepare(input).avif(options).toBuffer(),
        { name: 'TypeError', code: 'ERR_INVALID_OPTIONS' },
      )
    }
  })
})

describe('avif output without libavif', () => {
  test('is unsupported', { skip: avif.supported }, async () => {
    const input = await fromRaw(pattern(8, 8)).png().toBuffer()
    await assertRejectsWithCode(
      pool.prepare(input).avif().toBuffer(),
      'ERR_UNSUPPORTED_OUTPUT_FORMAT',
    )
  })

  test('when disabled', { skip: backend === 'wasm' }, async (t) => {
    setEnv(t, { NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF: '1' })
    await using disabled = new Pool()
    const input = await fromRaw(pattern(8, 8)).png().toBuffer()
    await assert.rejects(disabled.prepare(input).avif().toBuffer(), {
      code: 'ERR_UNSUPPORTED_OUTPUT_FORMAT',
      message: /NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF/,
    })
  })
})
