# Configuring worker cgroups

On Linux, the `cgroup` pool option (or `NEXT_SAFE_IMAGE_OPTIMIZATION_CGROUP`) runs each native worker in its own [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) on top of `RLIMIT_DATA`, `RLIMIT_AS`, and `seccomp`. Each worker's cgroup sets `memory.max` (`limitMemoryBytes + 32 MiB`, including kernel memory such as page tables), `memory.swap.max = 0`, and `pids.max = 1`.

See [Safety model — Worker cgroups](safety.md#worker-cgroups) for security details.

## Required layout

cgroup v2 does not allow a cgroup with child controllers (`cgroup.subtree_control`) to contain processes directly. Node.js must run in a child cgroup so the pool can create worker cgroups alongside it:

```text
/sys/fs/cgroup/.../my-app/   # Parent cgroup (no processes; +memory +pids enabled)
├── main/                    # Node.js process and fork server
├── nsio-<pid>-0-0-0/        # Worker cgroup (reused across requests)
└── nsio-<pid>-0-0-1/
```

The parent cgroup must be cgroup v2 (mounted at `/sys/fs/cgroup`), have `memory` and `pids` in `cgroup.controllers`, contain no processes directly, and be writable by the Node.js user (including `cgroup.subtree_control` and `cgroup.procs`).

## Enabling cgroups

Prefer the environment variable so local dev environments (macOS, Windows, non-delegated Linux) need no code changes:

```sh
NEXT_SAFE_IMAGE_OPTIMIZATION_CGROUP=auto
```

Or pass `cgroup: 'auto'` (uses the parent of Node's cgroup from `/proc/self/cgroup`) or an explicit path like `cgroup: '/sys/fs/cgroup/my-app'` to `new Pool()`. If setup fails, `new Pool()` throws `ERR_BACKEND_UNAVAILABLE` rather than falling back.

## Setup

### systemd (recommended)

On **systemd 254+** (Debian 13, Ubuntu 24.04+, Fedora, RHEL 10), add `Delegate=memory pids` and `DelegateSubgroup=main` to your service unit:

```ini
[Service]
User=node
Delegate=memory pids
DelegateSubgroup=main
Environment=NEXT_SAFE_IMAGE_OPTIMIZATION_CGROUP=auto
ExecStart=/usr/bin/node server.js
```

To test interactively without a unit file:

```sh
systemd-run --user --wait --pipe --same-dir \
  -p Delegate="memory pids" -p DelegateSubgroup=main \
  -E PATH="$PATH" -E NEXT_SAFE_IMAGE_OPTIMIZATION_CGROUP=auto \
  node server.js
```

On **older systemd (< 254, e.g. Ubuntu 22.04 / Debian 12)** without `DelegateSubgroup=`, keep `Delegate=memory pids` and move into a child cgroup in a small wrapper script:

```sh
#!/bin/sh
set -eu
parent="/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)"
mkdir -p "${parent}/main"
echo $$ > "${parent}/main/cgroup.procs"
exec /usr/bin/node "$@"
```

### Containers (Docker / Podman)

Containers normally mount `/sys/fs/cgroup` read-only and run PID 1 in `/`. To enable worker cgroups, run with a **private cgroup namespace** (`--cgroupns=private`) and a writable `/sys/fs/cgroup`, then move into a child cgroup and drop privileges in your entrypoint:

```sh
#!/bin/sh
set -eu
APP_USER="${APP_USER:-node}"
mkdir -p /sys/fs/cgroup/main
echo $$ > /sys/fs/cgroup/main/cgroup.procs
chown "${APP_USER}:${APP_USER}" \
  /sys/fs/cgroup /sys/fs/cgroup/cgroup.procs /sys/fs/cgroup/cgroup.subtree_control \
  /sys/fs/cgroup/main /sys/fs/cgroup/main/cgroup.procs
exec setpriv --reuid="${APP_USER}" --regid="${APP_USER}" --init-groups -- "$@"
```

> [!WARNING]
> Never mount `/sys/fs/cgroup` read-write without `--cgroupns=private`. On managed platforms like standard Kubernetes pods where `/sys/fs/cgroup` is read-only, leave `cgroup` unset — `RLIMIT_DATA`, `RLIMIT_AS`, and `seccomp` still apply.

## Verifying

Run from the same user and cgroup as your Node.js service:

```sh
cat /proc/self/cgroup                                    # Expect: 0::/.../main (not /)
NEXT_SAFE_IMAGE_OPTIMIZATION_CGROUP=auto node -e "
const { Pool } = require('@next/safe-image-optimization')
const p = new Pool()
p.outputFormats().then(() => p.close()).then(() => console.log('ok'))
"
```

## Best practices

- **Run non-root with `seccomp` enabled.** Worker cgroups are owned by the Node.js user; `seccomp` is what prevents a compromised worker from leaving its cgroup or raising `memory.max`. Do not set `NEXT_SAFE_IMAGE_OPTIMIZATION_DANGEROUSLY_IGNORE_SECCOMP_FAILURES=1`.
- **Delegate only `memory` and `pids`.** Prefer `Delegate=memory pids` over `Delegate=yes`.
- **Budget service memory for concurrency.** Allow `maxWorkers * (limitMemoryBytes + 32 MiB)` plus Node.js and the fork server (shared pages like the worker binary and `libavif` are charged to Node's cgroup).
- **Call `await pool.close()` on shutdown** to remove worker cgroups immediately (stale `nsio-<pid>-...` directories from crashed processes are cleaned up by the next pool).

## Troubleshooting

| Error                                       | Fix                                                                                                                    |
| ------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `cgroup v2 isn't available`                 | Enable cgroup v2 (`systemd.unified_cgroup_hierarchy=1`) and ensure `/proc` is mounted.                                 |
| `this process is in the root cgroup`        | Move Node.js into a child cgroup (`DelegateSubgroup=main` or entrypoint script) or pass an explicit parent path.       |
| `failed to enable ... (EBUSY)`              | Parent cgroup still contains processes; move them into a child cgroup.                                                 |
| `failed to enable ... (EACCES)` / `(EROFS)` | Delegate the cgroup to the Node.js user (`Delegate=memory pids`, or `chown` with a writable private `/sys/fs/cgroup`). |
| `failed to enable ... (ENOENT)`             | Verify the parent path exists and `memory`/`pids` are listed in its `cgroup.controllers`.                              |
| `ERR_WORKER_SPAWN` on request               | Ensure Node.js is in a child of the parent cgroup and its user can write to the parent's `cgroup.procs`.               |
