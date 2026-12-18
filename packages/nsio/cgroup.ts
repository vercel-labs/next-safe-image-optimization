// Optional cgroups (v2) for native workers on Linux (the `cgroup` pool option), on top of their
// rlimits: each worker runs in its own cgroup, whose `memory.max` also counts what the rlimits
// don't (kernel memory, like page tables), and whose `pids.max` stops it from starting anything.
//
// Node only creates the cgroups and sets their limits. Each worker moves itself into one before it
// reads any input (`linux_sandbox::join_cgroup`), which costs nothing measurable, unlike creating a
// cgroup per worker. So a pool keeps its cgroups, and workers take turns in them.

import { mkdirSync, readFileSync, readdirSync, rmdirSync, writeFileSync } from 'node:fs'
import { dirname, isAbsolute, join } from 'node:path'
import { threadId } from 'node:worker_threads'

import { OUT_OF_MEMORY_MESSAGE, failure } from './protocol.js'
import type { WorkerError } from './protocol.js'

const CGROUP_ROOT = '/sys/fs/cgroup'

/** `nsio-<pid>-<thread>-<pool>-<number>`, so that a later process can tell which ones are stale. */
const NAME = /^nsio-(\d+)-\d+-\d+-\d+$/

let pools = 0

export interface WorkerCgroup {
  readonly path: string
  /** `memory.events`' `oom_kill` count when the last worker exited. */
  oomKills: number
}

function errorCode(error: unknown): string {
  return String((error as NodeJS.ErrnoException).code ?? error)
}

/** The cgroup that `'auto'` creates workers' cgroups in: the parent of this process's. */
function parentOfOwn(): string {
  let own: string | undefined
  try {
    // cgroup v2's line is `0::<path>`.
    own = /^0::(.*)$/m.exec(readFileSync('/proc/self/cgroup', 'utf8'))?.[1]
  } catch {
    // Reported below.
  }
  if (own === undefined) {
    throw new Error("cgroup v2 isn't available (see /proc/self/cgroup)")
  }
  if (own === '/') {
    throw new Error(
      'this process is in the root cgroup, so it has no parent to create cgroups in. Move it ' +
        "into a child cgroup, or pass a cgroup's path",
    )
  }
  return join(CGROUP_ROOT, dirname(own))
}

function isRunning(pid: number): boolean {
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return errorCode(error) !== 'ESRCH'
  }
}

/** A pool's cgroups, one per running worker. */
export class Cgroups {
  #parent: string
  #prefix: string
  #memoryMax: string
  #all: WorkerCgroup[] = []
  #free: WorkerCgroup[] = []

  /**
   * `setting` is `'auto'`, or the path of a cgroup to create them in. Throws if that can't work
   * (with a message for `ERR_BACKEND_UNAVAILABLE`).
   */
  constructor(setting: string, memoryLimit: number) {
    if (setting !== 'auto' && !isAbsolute(setting)) {
      throw new Error(`"${setting}" isn't "auto" or an absolute path`)
    }
    this.#parent = setting === 'auto' ? parentOfOwn() : setting
    this.#prefix = `nsio-${process.pid}-${threadId}-${pools++}-`
    // Exactly the limit, so a compromised worker can't exceed it at all. The cgroup also counts
    // what `RLIMIT_DATA` doesn't (the stack, pages of the binary and libavif that the worker is
    // the first to read, and kernel memory), so a worker within a few MiB of the limit is killed
    // by the cgroup before an allocation fails (`release` reports both the same way).
    this.#memoryMax = memoryLimit === 0 ? 'max' : String(memoryLimit)
    try {
      // Fails with `EBUSY` if the cgroup has processes of its own: one with controllers for its
      // children can't.
      writeFileSync(join(this.#parent, 'cgroup.subtree_control'), '+memory +pids')
    } catch (error) {
      const hint =
        errorCode(error) === 'EBUSY'
          ? '. It must not contain processes itself, only in child cgroups (with systemd: ' +
            '`Delegate=yes` and `DelegateSubgroup=`)'
          : ''
      throw new Error(
        `failed to enable the memory and pids controllers in ${this.#parent} ` +
          `(${errorCode(error)})${hint}`,
      )
    }
    this.#removeStale()
  }

  /** Removes the cgroups of processes that exited without closing their pools. */
  #removeStale() {
    let names: string[] = []
    try {
      names = readdirSync(this.#parent)
    } catch {
      // Not listable, so there's nothing to clean up.
    }
    for (const name of names) {
      const pid = Number(NAME.exec(name)?.[1])
      if (Number.isInteger(pid) && pid !== process.pid && !isRunning(pid)) {
        try {
          rmdirSync(join(this.#parent, name))
        } catch {
          // Another process removed it, or its workers are still exiting.
        }
      }
    }
  }

  /** A cgroup without a worker, for the next one. Throws if creating one fails. */
  acquire(): WorkerCgroup {
    const free = this.#free.pop()
    if (free !== undefined) {
      return free
    }
    const path = join(this.#parent, `${this.#prefix}${this.#all.length}`)
    try {
      mkdirSync(path)
    } catch (error) {
      // Left by an earlier process with our pid.
      if (errorCode(error) !== 'EEXIST') {
        throw error
      }
    }
    writeFileSync(join(path, 'memory.max'), this.#memoryMax)
    // The worker is single-threaded, and never starts another process.
    writeFileSync(join(path, 'pids.max'), '1')
    try {
      // Otherwise, a worker over `memory.max` is swapped out instead of killed.
      writeFileSync(join(path, 'memory.swap.max'), '0')
    } catch (error) {
      // Only exists with swap accounting.
      if (errorCode(error) !== 'ENOENT') {
        throw error
      }
    }
    const cgroup = { path, oomKills: 0 }
    this.#all.push(cgroup)
    return cgroup
  }

  /**
   * Once the cgroup's worker has exited (or failed to start). Returns how to report its exit: a
   * worker that the cgroup's limit killed looks like any other crash.
   */
  release(cgroup: WorkerCgroup, exit?: WorkerError): WorkerError | undefined {
    let oomKills = cgroup.oomKills
    try {
      const events = readFileSync(join(cgroup.path, 'memory.events'), 'utf8')
      oomKills = Number(/^oom_kill (\d+)$/m.exec(events)?.[1] ?? oomKills)
    } catch {
      // Report the exit as it is.
    }
    const killed = oomKills > cgroup.oomKills
    cgroup.oomKills = oomKills
    this.#free.push(cgroup)
    return killed && exit?.code === 'ERR_WORKER_CRASHED'
      ? failure('ERR_LIMIT_EXCEEDED_MEMORY', OUT_OF_MEMORY_MESSAGE)
      : exit
  }

  /** Once every worker has exited. */
  close() {
    for (const { path } of this.#all.splice(0)) {
      try {
        rmdirSync(path)
      } catch {
        // A later pool removes it (`#removeStale`), once this process exits.
      }
    }
    this.#free = []
  }
}
