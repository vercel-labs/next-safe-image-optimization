//! The worker's sandbox on Linux: a memory limit, exiting with the parent, and (on x86_64, aarch64,
//! and riscv64) seccomp filters.

use std::io;
use std::path::Path;

/// The most the main thread's stack may grow to (Linux's usual default), since `RLIMIT_DATA`
/// doesn't count it, and the limit inherited from Node may be unlimited.
const MAX_STACK_BYTES: u64 = 8 * 1024 * 1024;

/// How much address space a worker may map on top of `limitMemoryBytes` and what's mapped at
/// startup: the stack's growth (`MAX_STACK_BYTES`), and room for mappings that `RLIMIT_DATA`
/// doesn't count (like `PROT_NONE` guard pages). This is also how far a compromised worker can
/// exceed `limitMemoryBytes`, so keep it small. glibc reserves 64 MiB for every thread's arena, so
/// threads would need more (or `M_ARENA_MAX`).
const ADDRESS_SPACE_SLACK_BYTES: u64 = 32 * 1024 * 1024;

/// Sets a resource's soft and hard limits to `bytes`.
macro_rules! set_limit {
    ($resource:expr, $bytes:expr $(,)?) => {{
        let bytes = libc::rlim_t::try_from($bytes).unwrap_or(libc::RLIM_INFINITY);
        let limit = libc::rlimit {
            rlim_cur: bytes,
            rlim_max: bytes,
        };
        // The resource's type depends on the libc.
        if unsafe { libc::setrlimit($resource, &limit) } != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }};
}

/// Sets the hard (and soft) `RLIMIT_DATA`, which enforces `limitMemoryBytes` on Linux, for every
/// allocation: Rust's, the C libraries', and libavif's and libaom's (loaded at runtime). Allocations
/// past it fail, so `ExitOnOom` exits with `EXIT_OUT_OF_MEMORY`, but it can't distinguish going
/// over the limit from any other allocation failure.
///
/// Linux counts private writable mappings (so all of `malloc`'s memory, but not code or address
/// space that's only reserved). Not on macOS, which counts all reserved address space (hundreds of
/// GiB at startup on arm64), and rejects any smaller limit with `EINVAL`.
///
/// It doesn't count shared mappings, stacks (`MAP_GROWSDOWN`, or the main thread's, which this
/// caps with `RLIMIT_STACK`), or page tables, which nothing here allocates, but a compromised
/// worker could. `limit_address_space` and the seccomp filters cover those.
pub fn limit_process_memory(bytes: u64) -> io::Result<()> {
    set_limit!(libc::RLIMIT_DATA, bytes)?;

    let mut stack = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut stack) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let max = libc::rlim_t::try_from(MAX_STACK_BYTES).unwrap_or(libc::RLIM_INFINITY);
    stack.rlim_cur = stack.rlim_cur.min(max);
    stack.rlim_max = stack.rlim_max.min(max);
    if unsafe { libc::setrlimit(libc::RLIMIT_STACK, &stack) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Sets the hard (and soft) `RLIMIT_AS` to what's mapped now, plus `bytes` (`limitMemoryBytes`)
/// and `ADDRESS_SPACE_SLACK_BYTES`. Unlike `RLIMIT_DATA`, it counts every mapping, however it was
/// created (shared, stacks, read-only, reserved, or moved with `mremap`), so it bounds what a
/// compromised worker can map, including the address space that its page tables can cover.
///
/// `RLIMIT_DATA` stays the limit that allocations reach: this one only allows more. So call it
/// after everything that's mapped at startup (libavif and its dependencies), and before forking.
pub fn limit_address_space(bytes: u64) -> io::Result<()> {
    let statm = std::fs::read_to_string("/proc/self/statm")?;
    let pages = statm
        .split_ascii_whitespace()
        .next()
        .and_then(|pages| pages.parse::<u64>().ok())
        .ok_or(io::ErrorKind::InvalidData)?;
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })
        .map_err(|_| io::ErrorKind::InvalidData)?;
    set_limit!(
        libc::RLIMIT_AS,
        pages
            .saturating_mul(page_size)
            .saturating_add(bytes)
            .saturating_add(ADDRESS_SPACE_SLACK_BYTES),
    )
}

/// Moves this process into a cgroup (v2) that the parent created, with its own `memory.max` and
/// `pids.max` (the `cgroup` pool option, see `packages/nsio/cgroup.ts`). Unlike the rlimits, it
/// counts the memory that the worker really uses, including the kernel's for it (like page tables).
///
/// Memory stays charged to the cgroup that allocated it, so call this before allocating anything
/// that matters. The seccomp filters keep the worker in: leaving (or raising the limit, since the
/// cgroup's files belong to the worker's own user) takes `open`.
pub fn join_cgroup(cgroup: &Path) -> io::Result<()> {
    std::fs::write(cgroup.join("cgroup.procs"), "0")
}

/// Asks the kernel to kill us when the parent exits. Strictly, this fires when the parent *thread*
/// that spawned us exits: for Node, the JS thread that started the worker (or fork server), which
/// also owns its pipes. The fork server is single-threaded.
pub fn exit_with_parent(parent: Option<u32>) {
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    // In case the parent exited before `prctl`.
    if parent.is_some_and(|pid| unsafe { libc::getppid() } as u32 != pid) {
        nsio_core::exit_immediately(0);
    }
}

#[cfg(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
))]
pub use self::seccomp::{Filters, compile_filters, enable};

#[cfg(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
))]
mod seccomp {
    use std::collections::BTreeMap;

    use libc::{EPERM, c_long};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    /// Everything the worker needs after startup: reading requests and writing responses (and
    /// rav1d's logging, to stderr), memory management, threads synchronizing, and exiting.
    /// Anything else (opening files, sockets, spawning processes, etc.) fails with `EPERM`, except
    /// for `KILLED`. `mmap` is also allowed, but only for what allocators need (see
    /// `compile_filters`).
    const ALLOWED: &[c_long] = &[
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_brk,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_mprotect,
        libc::SYS_madvise,
        libc::SYS_futex,
        libc::SYS_sched_yield,
        libc::SYS_getrandom,
        libc::SYS_clock_gettime,
        libc::SYS_restart_syscall,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigaction,
        libc::SYS_sigaltstack,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ];

    /// Kill the whole process instead. `abort` raises `SIGABRT` with these (glibc's with
    /// `tgkill(getpid(), gettid(), SIGABRT)`, musl's with `tkill`), so it ends the worker with
    /// `SIGSYS` instead. The filter can't only allow signaling the worker itself: it's compiled
    /// before forking, so it can't contain the worker's pid. And signaling any other process owned
    /// by the same user (like Node or the fork server) only kills the worker.
    const KILLED: &[c_long] = &[libc::SYS_tgkill, libc::SYS_tkill];

    /// Two filters, because seccompiler's have a single action for matched syscalls. The kernel
    /// takes the strictest action of all filters, so the `KILLED` filter wins over the allowlist's
    /// `EPERM`.
    pub struct Filters {
        killed: BpfProgram,
        allowed: BpfProgram,
    }

    pub fn compile_filters() -> Result<Filters, seccompiler::Error> {
        let arch = TargetArch::try_from(std::env::consts::ARCH)?;
        let filter = |rules: BTreeMap<c_long, Vec<SeccompRule>>, other, matched| {
            SeccompFilter::new(rules, other, matched, arch).and_then(BpfProgram::try_from)
        };
        let unconditional = |syscalls: &[c_long]| -> BTreeMap<_, _> {
            syscalls.iter().map(|&nr| (nr, Vec::new())).collect()
        };
        let mut allowed = unconditional(ALLOWED);
        // Only private anonymous mappings, which `RLIMIT_DATA` counts once they're writable (also
        // if `mprotect` makes them so later). Not shared ones (`MAP_SHARED` and
        // `MAP_SHARED_VALIDATE`, both in `MAP_TYPE`) or stacks (`MAP_GROWSDOWN`), which it doesn't
        // count, files, or `MAP_HUGETLB`. Other flags (like glibc's `MAP_NORESERVE` and
        // `MAP_STACK`) don't matter. The flags are `mmap`'s fourth argument, an `int`, on every
        // architecture here.
        let private_anonymous = SeccompCondition::new(
            3,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(
                (libc::MAP_TYPE | libc::MAP_ANONYMOUS | libc::MAP_GROWSDOWN | libc::MAP_HUGETLB)
                    as u64,
            ),
            (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u64,
        )?;
        allowed.insert(
            libc::SYS_mmap,
            vec![SeccompRule::new(vec![private_anonymous])?],
        );
        Ok(Filters {
            killed: filter(
                unconditional(KILLED),
                SeccompAction::Allow,
                SeccompAction::KillProcess,
            )?,
            allowed: filter(
                allowed,
                SeccompAction::Errno(EPERM as u32),
                SeccompAction::Allow,
            )?,
        })
    }

    /// Installs the filters on every thread (`SECCOMP_FILTER_FLAG_TSYNC`). The worker is
    /// single-threaded, but a thread started before this would otherwise be unsandboxed. Also sets
    /// `PR_SET_NO_NEW_PRIVS`, which installing a filter without `CAP_SYS_ADMIN` requires.
    pub fn enable(filters: &Filters) -> Result<(), seccompiler::Error> {
        // The allowlist blocks `prctl` and `seccomp`, so it goes last.
        seccompiler::apply_filter_all_threads(&filters.killed)?;
        seccompiler::apply_filter_all_threads(&filters.allowed)
    }
}
