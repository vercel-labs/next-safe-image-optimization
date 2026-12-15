//! The worker's CPU time limit (the request's `cpuTimeoutMs`), as `RLIMIT_CPU`. Unlike the JS
//! wrapper's timers, the kernel enforces it, so it still works when Node's event loop is blocked,
//! and it doesn't count time that the worker spent waiting for a CPU.
//!
//! `RLIMIT_CPU` counts the process's total CPU time, so the JS wrapper only sends it to workers that
//! handle a single request (`replaceWorkerAfter: 1`). The worker sets it after reading its first
//! request, and before installing its seccomp filters, which don't allow `setrlimit` (see
//! `main.rs`).
//!
//! Sets both the soft and hard limits to the same value, so a compromised worker can't raise it.
//! On Linux the kernel sends `SIGKILL`, which can't be caught or ignored; on macOS it may send
//! `SIGXCPU` (whose default action also terminates the process). The pool can't tell `SIGKILL`
//! apart from other kills (like the OOM killer's), so it's reported as `ERR_WORKER_CRASHED`.

use std::io;

/// Sets `RLIMIT_CPU` to `ms`, rounded up to whole seconds (its resolution). It counts the process's
/// CPU time since it started, which also includes startup and reading the request, but that's
/// negligible for forked workers (their CPU time starts at zero when they're forked), and usually
/// covered by the rounding for spawned ones.
pub fn limit_cpu_time(ms: u64) -> io::Result<()> {
    let seconds = ms.div_ceil(1000);
    let limit = libc::rlimit {
        rlim_cur: seconds as libc::rlim_t,
        rlim_max: seconds as libc::rlim_t,
    };
    if unsafe { libc::setrlimit(libc::RLIMIT_CPU, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
