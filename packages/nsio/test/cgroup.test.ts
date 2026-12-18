// The `cgroup` pool option (native workers on Linux). It needs a cgroup that this process may
// create cgroups in (like a systemd service with `Delegate=yes` and `DelegateSubgroup=`), so these
// tests are skipped without one, unless `NSIO_TEST_REQUIRE_CGROUP=1`.

import assert from 'node:assert/strict'
import {
  chmodSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { describe, test } from 'node:test'

import { Cgroups } from '../dist/cgroup.js'
import { Pool, SafeImageOptimizationError, defaultPool } from '../dist/index.js'
import { NativeBackend } from '../dist/native.js'
import { assertOutOfMemory, fromRaw, pattern } from './helpers.ts'

const supported = defaultPool().backend === 'native' && process.platform === 'linux'

function unavailable(): string | undefined {
  try {
    new Cgroups('auto', 0)
    return undefined
  } catch (error) {
    return (error as Error).message
  }
}
const reason = supported ? unavailable() : 'only native workers on Linux'
if (reason !== undefined && process.env.NSIO_TEST_REQUIRE_CGROUP === '1') {
  throw new Error(`NSIO_TEST_REQUIRE_CGROUP is set, but cgroups can't be used: ${reason}`)
}

describe('cgroup', { skip: reason }, () => {
  /** Where `'auto'` creates this process's workers' cgroups. */
  const parent = () => {
    const own = /^0::(.*)$/m.exec(readFileSync('/proc/self/cgroup', 'utf8'))![1]
    return join('/sys/fs/cgroup', dirname(own))
  }
  const cgroups = () =>
    readdirSync(parent()).filter((name) => name.startsWith(`nsio-${process.pid}-`))

  for (const forkServer of [true, false]) {
    test(`workers run in their own cgroups (forkServer: ${forkServer})`, async () => {
      const before = cgroups()
      const pool = new Pool({ maxWorkers: 2, forkServer, cgroup: 'auto' })
      const input = await fromRaw(pattern(400, 300)).png().toBuffer()
      const images = 12
      await Promise.all(
        Array.from({ length: images }, () =>
          pool.prepare(input).resize({ width: 100 }).webp().toBuffer(),
        ),
      )
      // Reused, but there can be more than `maxWorkers`: a worker's replacement starts before
      // the worker has exited.
      const created = cgroups().filter((name) => !before.includes(name))
      assert.ok(created.length >= 2 && created.length < images, String(created))
      for (const name of created) {
        const limit = (file: string) => readFileSync(join(parent(), name, file), 'utf8').trim()
        assert.equal(limit('memory.max'), String(512 * 1024 * 1024))
        assert.equal(limit('pids.max'), '1')
        // Linux 5.19. Nothing is charged to a cgroup that no worker joined.
        if (existsSync(join(parent(), name, 'memory.peak'))) {
          assert.notEqual(limit('memory.peak'), '0')
        }
      }
      await pool.close()
      assert.deepEqual(cgroups(), before)
    })
  }

  test('limitMemoryBytes is still reported by the worker', async () => {
    const pool = new Pool({ maxWorkers: 1, limitMemoryBytes: 48 * 1024 * 1024, cgroup: 'auto' })
    try {
      const raw = pattern(3200, 3200)
      for (let i = 0; i < raw.data.length; i++) {
        raw.data[i] = (i * 2654435761) >>> 24
      }
      const large = await fromRaw(raw).png({ compressionLevel: 1 }).toBuffer()
      await assertOutOfMemory(pool.prepare(large).png({ compressionLevel: 0 }).toBuffer())
      const small = await fromRaw(pattern(30, 30)).png().toBuffer()
      await pool.prepare(small).png().toBuffer()
    } finally {
      await pool.close()
    }
  })

  test("a worker that the cgroup's limit kills ran out of memory", async () => {
    const dir = mkdtempSync(join(tmpdir(), 'nsio-test-'))
    // A worker that ignores its rlimits. Its arguments end with `--cgroup <path>`.
    const script = (body: string) => {
      const path = join(dir, `${body.length}.sh`)
      writeFileSync(path, `#!/bin/sh\necho 0 > "$5/cgroup.procs" || exit 1\n${body}\n`)
      chmodSync(path, 0o755)
      return path
    }
    const run = async (workerPath: string) => {
      const cgroups = new Cgroups('auto', 16 * 1024 * 1024)
      const backend = new NativeBackend({
        workerPath,
        maxWorkers: 1,
        idleTimeoutMs: 1000,
        replaceWorkerAfter: 1,
        memoryLimit: 16 * 1024 * 1024,
        forkServer: false,
        cgroups,
      })
      try {
        const run = () =>
          backend.run(Buffer.alloc(16), '{}', {
            kind: 'transform',
            outputFormat: 'png',
            timeoutMs: 30_000,
            maxResponseBytes: 1024,
          })
        // Twice, so the second worker reuses the first one's cgroup.
        return [(await run()).error?.code, (await run()).error?.code]
      } finally {
        await backend.close()
      }
    }
    // Doubles a string until the shell is killed.
    const grows = script('x=aaaaaaaaaaaaaaaa; while :; do x="$x$x"; done')
    assert.deepEqual(await run(grows), ['ERR_LIMIT_EXCEEDED_MEMORY', 'ERR_LIMIT_EXCEEDED_MEMORY'])
    assert.deepEqual(await run(script('kill -9 $$')), ['ERR_WORKER_CRASHED', 'ERR_WORKER_CRASHED'])
  })

  test("a cgroup that workers' cgroups can't be created in is rejected", () => {
    assert.throws(() => new Pool({ cgroup: 1 as never }), TypeError)
    // This process's own cgroup can't have controllers for children, since it has a process.
    const own = /^0::(.*)$/m.exec(readFileSync('/proc/self/cgroup', 'utf8'))![1]
    for (const cgroup of [
      'relative/path',
      '/sys/fs/cgroup/nsio-test-missing',
      join('/sys/fs/cgroup', own),
    ]) {
      assert.throws(
        () => new Pool({ cgroup }),
        (error: unknown) =>
          error instanceof SafeImageOptimizationError && error.code === 'ERR_BACKEND_UNAVAILABLE',
        cgroup,
      )
    }
  })
})
