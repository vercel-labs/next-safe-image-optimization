//! The worker's sandbox on Linux: a memory limit, exiting with the parent, and seccomp filters.

// Every Linux target we build (`scripts/platforms.mjs`) is one of seccompiler's architectures, so
// the rest of the worker treats Linux as having seccomp. A new one needs seccompiler support first.
#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
)))]
compile_error!("seccompiler doesn't support this architecture, so the worker can't be sandboxed");

use std::io;

/// Sets the hard (and soft) `RLIMIT_DATA`. Unlike the allocator's limit, this also covers libwebp,
/// mozjpeg, and libavif (C), but it can't distinguish going over the limit from any other
/// allocation failure.
///
/// Linux counts private writable mappings (so all of `malloc`'s memory, but not code or address
/// space that's only reserved). Not on macOS, which counts all reserved address space (hundreds of
/// GiB at startup on arm64), and rejects any smaller limit with `EINVAL`.
pub fn limit_process_memory(bytes: u64) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: bytes as libc::rlim_t,
        rlim_max: bytes as libc::rlim_t,
    };
    if unsafe { libc::setrlimit(libc::RLIMIT_DATA, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The default stack size for new threads, which libaom uses (it raises anything below 256 KiB to
/// that). Otherwise, glibc's default is `RLIMIT_STACK`'s soft limit (usually 8 MiB), and thread
/// stacks count against `RLIMIT_DATA`. libaom needs under 64 KiB.
pub const THREAD_STACK_BYTES: usize = 1024 * 1024;

/// Sets `THREAD_STACK_BYTES` as the default (with glibc, which is the only worker that loads
/// libavif).
pub fn limit_thread_stacks() -> io::Result<()> {
    #[cfg(target_env = "gnu")]
    unsafe {
        unsafe extern "C" {
            // glibc 2.18+.
            fn pthread_setattr_default_np(attr: *const libc::pthread_attr_t) -> libc::c_int;
        }
        let mut attr = std::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
        let error = libc::pthread_attr_init(attr.as_mut_ptr());
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        let mut error = libc::pthread_attr_setstacksize(attr.as_mut_ptr(), THREAD_STACK_BYTES);
        if error == 0 {
            error = pthread_setattr_default_np(attr.as_ptr());
        }
        libc::pthread_attr_destroy(attr.as_mut_ptr());
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
    }
    Ok(())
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

pub use self::seccomp::{Filters, compile_filters, enable};

pub mod threads;

mod seccomp {
    use std::io;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    use libc::{ENOSYS, EPERM, c_long};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    use crate::linux_sandbox::threads;

    /// Everything the worker needs after startup: reading requests and writing responses (and
    /// rav1d's logging, to stderr), memory management, threads synchronizing, and exiting.
    /// Anything else (opening files, sockets, spawning processes, etc.) fails with `EPERM`, except
    /// for `KILLED`.
    const ALLOWED: &[c_long] = &[
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_brk,
        libc::SYS_mmap,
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

    /// Also allowed when the worker may start threads: what glibc's `pthread_create` and new
    /// threads need, besides `clone` (only with `threads::CLONE_FLAGS`). `clone3` is allowed here,
    /// but the `enosys` filter fails it.
    const THREADS_ALLOWED: &[c_long] =
        &[libc::SYS_clone3, libc::SYS_rseq, libc::SYS_set_robust_list];

    /// Each seccompiler filter has a single action for the syscalls it matches, so there are
    /// several. The kernel takes the strictest action of all filters (kill, then an error, then
    /// asking the supervisor, then allowing), so the `killed` filter wins over the allowlist's
    /// `EPERM`. On a tie, it takes the most recently installed filter's, so filters that return
    /// different errors for the same syscall wouldn't work: `clone3` is allowed by the allowlist,
    /// and fails with `ENOSYS` from the `enosys` filter.
    pub struct Filters {
        killed: BpfProgram,
        allowed: BpfProgram,
        /// With threads, instead of `allowed`.
        allowed_with_threads: BpfProgram,
        /// `threads::SUPERVISED` syscalls go to the supervisor.
        supervised: BpfProgram,
        /// `clone3` fails with `ENOSYS`, so that glibc falls back to `clone`, whose flags (unlike
        /// `clone3`'s, which are in memory) a filter can check.
        enosys: BpfProgram,
    }

    pub fn compile_filters() -> Result<Filters, seccompiler::Error> {
        let arch = TargetArch::try_from(std::env::consts::ARCH)?;
        let filter = |rules: Vec<(c_long, Vec<SeccompRule>)>, other, matched| {
            SeccompFilter::new(rules.into_iter().collect(), other, matched, arch)
                .and_then(BpfProgram::try_from)
        };
        let unconditional = |syscalls: &[c_long]| {
            syscalls
                .iter()
                .map(|&nr| (nr, Vec::new()))
                .collect::<Vec<_>>()
        };
        let mut with_threads = unconditional(ALLOWED);
        with_threads.extend(unconditional(THREADS_ALLOWED));
        with_threads.push((
            libc::SYS_clone,
            vec![SeccompRule::new(vec![SeccompCondition::new(
                0,
                SeccompCmpArgLen::Qword,
                SeccompCmpOp::Eq,
                threads::CLONE_FLAGS,
            )?])?],
        ));
        let not_allowed = SeccompAction::Errno(EPERM as u32);
        Ok(Filters {
            killed: filter(
                unconditional(KILLED),
                SeccompAction::Allow,
                SeccompAction::KillProcess,
            )?,
            allowed: filter(
                unconditional(ALLOWED),
                not_allowed.clone(),
                SeccompAction::Allow,
            )?,
            allowed_with_threads: filter(with_threads, not_allowed, SeccompAction::Allow)?,
            supervised: threads::supervised_filter(threads::SUPERVISED)?,
            enosys: filter(
                unconditional(&[libc::SYS_clone3]),
                SeccompAction::Allow,
                SeccompAction::Errno(ENOSYS as u32),
            )?,
        })
    }

    /// Installs the filters on every thread (`SECCOMP_FILTER_FLAG_TSYNC`). The worker is
    /// single-threaded, but a thread started before this would otherwise be unsandboxed. Also sets
    /// `PR_SET_NO_NEW_PRIVS`, which installing a filter without `CAP_SYS_ADMIN` requires.
    ///
    /// Without `supervisor`, the worker can't start threads. With it, starting a thread (and a
    /// thread exiting) waits for the process at the other end of `supervisor`, which gets the
    /// filter's listener, to approve it (see `threads`). The supervised filter is installed
    /// without `TSYNC` (which `SECCOMP_FILTER_FLAG_NEW_LISTENER` can't be combined with before
    /// Linux 5.7), so the worker must be single-threaded.
    pub fn enable(filters: &Filters, supervisor: Option<&UnixStream>) -> io::Result<()> {
        let apply = |filter: &BpfProgram| {
            seccompiler::apply_filter_all_threads(filter).map_err(io::Error::other)
        };
        let allowed = match supervisor {
            Some(supervisor) => {
                let listener = threads::install_supervised(&filters.supervised)?;
                apply(&filters.enosys)?;
                threads::send_fd(supervisor, listener.as_fd())?;
                &filters.allowed_with_threads
            }
            None => &filters.allowed,
        };
        // The allowlist blocks `prctl` and `seccomp`, so it goes last.
        apply(&filters.killed)?;
        apply(allowed)
    }
}
