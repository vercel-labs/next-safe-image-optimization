//! Lets a sandboxed worker start a limited number of threads, with seccomp's user notifications
//! (Linux 5.5+): the worker's `clone` and `exit` syscalls wait for a supervisor (the fork server)
//! to approve them. The supervisor counts the worker's live threads, so even a compromised worker
//! can't start more than its limit. A thread can't fake exiting: letting `exit` continue ends it.
//!
//! The worker installs a filter that sends `SUPERVISED` syscalls to the supervisor
//! (`SECCOMP_RET_USER_NOTIF`), and sends it the filter's listener (`send_fd`), before the rest of
//! its sandbox (see `linux_sandbox::enable`). The allowlist only allows `clone` with glibc's flags
//! for a thread (`CLONE_FLAGS`): an error from any filter wins over asking the supervisor, so the
//! supervisor never sees another `clone`. `clone3` fails with `ENOSYS`, so that glibc falls back to
//! `clone`.
//!
//! The supervisor lets each syscall continue (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`, Linux 5.5), or
//! fails `clone` with `EAGAIN` (like glibc's `pthread_create` when the system is out of threads).
//! Continuing has a race for syscalls whose arguments point to memory, which the target could change
//! after the supervisor checked them, but these decisions only depend on the syscall number and
//! `clone`'s flags (a register). If the supervisor closes the listener, supervised syscalls fail
//! with `ENOSYS`, which glibc retries forever for `exit`: so the supervisor kills a worker it can't
//! supervise, and on Linux, workers die with the fork server (`PR_SET_PDEATHSIG`).
//!
//! `probe` checks whether the kernel supports all of this (not before Linux 5.5, or under QEMU's
//! user mode emulation, and possibly not in other sandboxes, like gVisor).

use std::io;
use std::mem::{self, size_of};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::ptr;
use std::sync::OnceLock;

use libc::c_long;
use seccompiler::{BpfProgram, SeccompAction, SeccompApply, SeccompFilter, TargetArch};

use crate::scm_rights;

/// glibc's flags for a new thread (`create_thread`, in `sysdeps/unix/sysv/linux/createthread.c`
/// before glibc 2.34, and `nptl/pthread_create.c` since), unchanged since before 2.28 (the oldest the
/// worker supports), and the same for `clone3`. They're `clone`'s first argument on every
/// architecture with seccomp filters.
pub const CLONE_FLAGS: u64 = (libc::CLONE_VM
    | libc::CLONE_FS
    | libc::CLONE_FILES
    | libc::CLONE_SYSVSEM
    | libc::CLONE_SIGHAND
    | libc::CLONE_THREAD
    | libc::CLONE_SETTLS
    | libc::CLONE_PARENT_SETTID
    | libc::CLONE_CHILD_CLEARTID) as u64;

/// What the worker's supervisor approves.
pub const SUPERVISED: &[c_long] = &[libc::SYS_clone, libc::SYS_exit];

/// A filter that sends `syscalls` to the supervisor, and allows everything else.
pub(crate) fn supervised_filter(syscalls: &[c_long]) -> Result<BpfProgram, seccompiler::Error> {
    let arch = TargetArch::try_from(std::env::consts::ARCH)?;
    let rules = syscalls.iter().map(|&nr| (nr, Vec::new())).collect();
    let filter = SeccompFilter::new(rules, SeccompAction::Allow, SeccompAction::UserNotif, arch)?;
    Ok(BpfProgram::try_from(filter)?)
}

/// Installs a filter from `supervised_filter` on the calling thread (not with `TSYNC`, which can
/// only be combined with a listener since Linux 5.7), and returns its listener.
pub(crate) fn install_supervised(filter: &BpfProgram) -> io::Result<OwnedFd> {
    SeccompApply::new()
        .apply_with_listener(filter)
        .map_err(io::Error::other)
}

/// The kernel's sizes of `seccomp_notif` and `seccomp_notif_resp`, which can be larger than
/// `libc`'s in newer kernels, or `None` if it doesn't support user notifications.
fn kernel_sizes() -> Option<(usize, usize)> {
    static SIZES: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    *SIZES.get_or_init(|| {
        let mut sizes: libc::seccomp_notif_sizes = unsafe { mem::zeroed() };
        let result = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_GET_NOTIF_SIZES,
                0,
                &mut sizes,
            )
        };
        (result == 0).then(|| {
            (
                usize::from(sizes.seccomp_notif).max(size_of::<libc::seccomp_notif>()),
                usize::from(sizes.seccomp_notif_resp).max(size_of::<libc::seccomp_notif_resp>()),
            )
        })
    })
}

/// A zeroed buffer of at least `bytes`, aligned for the notification structs.
fn buffer(bytes: usize) -> Vec<u64> {
    vec![0; bytes.div_ceil(size_of::<u64>())]
}

/// Receives a notification, or `None` if its target was interrupted (killed) first.
fn receive(listener: BorrowedFd) -> io::Result<Option<libc::seccomp_notif>> {
    let (size, _) = kernel_sizes().ok_or_else(|| io::Error::from_raw_os_error(libc::ENOSYS))?;
    // The kernel requires it to be zeroed.
    let mut notification = buffer(size);
    let result = unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_RECV,
            notification.as_mut_ptr(),
        )
    };
    if result != 0 {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT | libc::EINTR) => Ok(None),
            _ => Err(err),
        };
    }
    // SAFETY: at least as large, aligned, and initialized by the kernel.
    Ok(Some(unsafe {
        ptr::read(notification.as_ptr().cast::<libc::seccomp_notif>())
    }))
}

/// Lets the syscall continue (`error` 0), or fails it with `error`. Succeeds if the target was
/// interrupted (killed) first.
fn respond(listener: BorrowedFd, id: u64, error: i32) -> io::Result<()> {
    let (_, size) = kernel_sizes().ok_or_else(|| io::Error::from_raw_os_error(libc::ENOSYS))?;
    let mut buffer = buffer(size);
    // SAFETY: at least as large, and aligned. The rest stays zeroed.
    let response = unsafe { &mut *buffer.as_mut_ptr().cast::<libc::seccomp_notif_resp>() };
    response.id = id;
    if error == 0 {
        response.flags = libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE as u32;
    } else {
        response.error = -error;
    }
    let result = unsafe {
        libc::ioctl(
            listener.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_SEND,
            buffer.as_mut_ptr(),
        )
    };
    if result != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            return Err(err);
        }
    }
    Ok(())
}

/// Approves a worker's threads, up to its limit.
pub struct Supervisor {
    listener: OwnedFd,
    /// Including the main thread.
    live: u32,
    max: u32,
}

impl Supervisor {
    /// For the listener of a single-threaded worker, which may have up to `max` threads (including
    /// its main thread).
    pub fn new(listener: OwnedFd, max: u32) -> Self {
        Self {
            listener,
            live: 1,
            max,
        }
    }

    /// Handles one notification. Blocks until there is one. An error means that the listener
    /// can't be used, so the worker should be killed.
    pub fn handle(&mut self) -> io::Result<()> {
        let Some(notification) = receive(self.listener.as_fd())? else {
            return Ok(());
        };
        let data = notification.data;
        let error = match c_long::from(data.nr) {
            // The allowlist only allows these flags, so this is in case of a bug in the filters.
            libc::SYS_clone if data.args[0] != CLONE_FLAGS => libc::EPERM,
            libc::SYS_clone if self.live < self.max => {
                // If `clone` then fails, this overcounts, which only hurts the worker.
                self.live += 1;
                0
            }
            libc::SYS_clone => libc::EAGAIN,
            libc::SYS_exit => {
                self.live = self.live.saturating_sub(1);
                0
            }
            _ => libc::EPERM,
        };
        respond(self.listener.as_fd(), notification.id, error)
    }
}

impl AsRawFd for Supervisor {
    fn as_raw_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }
}

/// Sends a listener over `socket` (with a one-byte message), for `receive_fd`.
pub(crate) fn send_fd(socket: &UnixStream, fd: BorrowedFd) -> io::Result<()> {
    match scm_rights::send_with_fd(socket.as_fd(), &[0], fd)? {
        1 => Ok(()),
        _ => Err(io::ErrorKind::WriteZero.into()),
    }
}

/// Receives a listener from `send_fd`, or `None` if the socket closed first. Blocks.
pub fn receive_fd(socket: &UnixStream) -> io::Result<Option<OwnedFd>> {
    match scm_rights::receive_with_fd(socket.as_fd(), &mut [0])? {
        (_, Some(fd)) => Ok(Some(fd)),
        (0, None) => Ok(None),
        (_, None) => Err(io::Error::other("no file descriptor was received")),
    }
}

/// Whether the kernel supports supervising threads: a child process installs a filter that sends
/// `getppid` to us, and we let it continue. Forks, so the caller must be single-threaded, and
/// waits for the child, so it must not reap children concurrently (like with a `SIGCHLD` handler
/// that calls `waitpid(-1)`).
pub fn probe() -> bool {
    let Ok(filter) = supervised_filter(&[libc::SYS_getppid]) else {
        return false;
    };
    if kernel_sizes().is_none() {
        return false;
    }
    let Ok((ours, theirs)) = UnixStream::pair() else {
        return false;
    };
    let parent = unsafe { libc::getpid() };
    match unsafe { libc::fork() } {
        -1 => false,
        0 => {
            drop(ours);
            let ok = install_supervised(&filter)
                .and_then(|listener| send_fd(&theirs, listener.as_fd()))
                .is_ok()
                && unsafe { libc::syscall(libc::SYS_getppid) } == c_long::from(parent);
            unsafe { libc::_exit(if ok { 0 } else { 1 }) }
        }
        child => {
            drop(theirs);
            let approved = approve_probe(&ours);
            // Closing the listener (if it's still pending) fails the child's `getppid` with `ENOSYS`.
            let mut status = 0;
            while unsafe { libc::waitpid(child, &mut status, 0) } < 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
            approved && libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
        }
    }
}

fn approve_probe(socket: &UnixStream) -> bool {
    let Ok(Some(listener)) = receive_fd(socket) else {
        return false;
    };
    let mut fd = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut fd, 1, 5000) } != 1 || fd.revents & libc::POLLIN == 0 {
        return false;
    }
    match receive(listener.as_fd()) {
        Ok(Some(notification)) if c_long::from(notification.data.nr) == libc::SYS_getppid => {
            // Fails with `EINVAL` before Linux 5.5, which doesn't have `CONTINUE`.
            respond(listener.as_fd(), notification.id, 0).is_ok()
        }
        _ => false,
    }
}
