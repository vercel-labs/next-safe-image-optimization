//! The worker process. The JS wrapper (`packages/nsio/native.ts`) spawns it with the arguments
//! `<version> <parent pid> <memory limit in bytes, or 0> [flags]`, an empty environment, and pipes
//! for stdin and stdout. On unix, it instead spawns it once as a fork server (`--fork-server`), which
//! forks workers with the same setup, except that stdin and stdout are a Unix socket (see
//! `fork_server.rs`). The only environment variable it may get is
//! `NEXT_SAFE_IMAGE_OPTIMIZATION_DANGEROUSLY_IGNORE_SECCOMP_FAILURES=1`, which runs workers without
//! seccomp filters if installing them fails (like under QEMU's user mode emulation), instead of
//! exiting.
//!
//! The flags are `--fork-server`, where to load libavif from (for AVIF output), from environment
//! variables that `native.ts` reads: `--disable-libavif`, `--disable-libavif-homebrew` (macOS), and
//! `--libavif-path <path>`, and `--max-threads-per-image <n>` (1 by default), how many threads an
//! encoder may use. On Linux, workers can only start threads with the fork server, which approves
//! each one (see `linux_sandbox::threads`), and only if the kernel supports that. Otherwise, they
//! use one.
//!
//! Requests arrive on stdin as `[u64 LE length][request]`, and responses are written to stdout,
//! after `DECODED_FRAME` for transforms (see `nsio_core::protocol`). The worker handles one request
//! at a time, and never outlives its parent: on Linux, `PR_SET_PDEATHSIG` kills it when the parent
//! exits, even mid-request, and it only notices stdin closing between requests. `PR_SET_PDEATHSIG`
//! isn't cross-platform, so on macOS and Windows a reader thread instead watches for stdin closing
//! and exits the process as soon as it does, even mid-request (see `requests`).

use std::ffi::OsStr;
use std::io::{self, Read, Write};
#[cfg(not(target_os = "linux"))]
use std::sync::mpsc;
#[cfg(not(target_os = "linux"))]
use std::thread;

use nsio_core::protocol::{
    self, DECODED_FRAME, EXIT_INVALID_FRAME, EXIT_SANDBOX_FAILED, EXIT_VERSION_MISMATCH,
};
use nsio_core::{AvifSource, Isolation, Sandbox, ThreadsUnsupportedReason, exit_immediately};
#[cfg(target_os = "linux")]
use nsio_worker::linux_sandbox;

#[cfg(unix)]
mod fork_server;
#[cfg(unix)]
mod node_ipc;

#[global_allocator]
static GLOBAL: nsio_core::ExitOnOom = nsio_core::ExitOnOom;

fn main() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(env!("CARGO_PKG_VERSION"))) {
        exit_immediately(EXIT_VERSION_MISMATCH);
    }
    let mut number = || {
        args.next()
            .and_then(|arg| arg.to_str()?.parse::<u64>().ok())
    };
    let parent = number().and_then(|pid| u32::try_from(pid).ok());
    let memory_limit = number().unwrap_or(0);
    let mut fork_server = false;
    let mut avif = AvifSource::Default { homebrew: true };
    let mut max_threads: u32 = 1;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--fork-server") => fork_server = true,
            Some("--disable-libavif") => avif = AvifSource::Disabled,
            Some("--disable-libavif-homebrew") => {
                if let AvifSource::Default { homebrew } = &mut avif {
                    *homebrew = false;
                }
            }
            Some("--libavif-path") => {
                let Some(path) = args.next() else {
                    exit_immediately(EXIT_INVALID_FRAME);
                };
                if !matches!(avif, AvifSource::Disabled) {
                    avif = AvifSource::Path(path.into());
                }
            }
            Some("--max-threads-per-image") => {
                match args.next().and_then(|arg| arg.to_str()?.parse().ok()) {
                    Some(threads) if threads >= 1 => max_threads = threads,
                    _ => exit_immediately(EXIT_INVALID_FRAME),
                }
            }
            // The parent is trusted, and passes the same version, so this is a bug.
            _ => exit_immediately(EXIT_INVALID_FRAME),
        }
    }

    // Forked workers inherit the limit.
    #[cfg(target_os = "linux")]
    if memory_limit > 0 && linux_sandbox::limit_process_memory(memory_limit).is_err() {
        exit_immediately(EXIT_SANDBOX_FAILED);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = memory_limit;

    #[cfg(target_os = "linux")]
    linux_sandbox::exit_with_parent(parent);
    #[cfg(not(target_os = "linux"))]
    let _ = parent;

    // Before forking, so that forked workers share the compiled filter, and because the fork server
    // clears its environment.
    #[cfg(target_os = "linux")]
    let (filters, ignore_seccomp_failures) = (
        linux_sandbox::compile_filters().unwrap_or_else(|_| exit_immediately(EXIT_SANDBOX_FAILED)),
        std::env::var_os("NEXT_SAFE_IMAGE_OPTIMIZATION_DANGEROUSLY_IGNORE_SECCOMP_FAILURES")
            .is_some_and(|value| value == "1"),
    );

    // Before forking, so that forked workers inherit the library, and before the sandbox, which
    // doesn't allow opening it. If it fails, AVIF output is unsupported (the error is reported by
    // capabilities requests, and AVIF transforms).
    nsio_core::init_avif(avif);

    // Before forking, so that the fork server probes the kernel once.
    let (threads, threads_unsupported) = thread_limit(max_threads, fork_server);

    #[cfg(unix)]
    let supervisor = if fork_server {
        let server = std::process::id();
        let supervisor = fork_server::serve(threads);
        // Now in a forked worker, which doesn't inherit `PR_SET_PDEATHSIG`.
        #[cfg(target_os = "linux")]
        linux_sandbox::exit_with_parent(Some(server));
        #[cfg(not(target_os = "linux"))]
        let _ = server;
        supervisor
    } else {
        None
    };
    #[cfg(not(unix))]
    let _ = fork_server;

    let mut output = take_stdout();

    #[cfg(target_os = "linux")]
    {
        if supervisor.is_some() && linux_sandbox::limit_thread_stacks().is_err() {
            exit_immediately(EXIT_SANDBOX_FAILED);
        }
        let enabled = linux_sandbox::enable(&filters, supervisor.as_ref());
        // So that the fork server stops waiting for the listener, if it wasn't sent.
        drop(supervisor);
        nsio_core::set_sandbox(match enabled {
            Ok(()) => Sandbox {
                isolation: Isolation::Seccomp,
                max_threads_per_image: threads,
                threads_unsupported_reason: threads_unsupported,
            },
            // Some filters may be installed, so supervised syscalls could fail.
            Err(_) if ignore_seccomp_failures => Sandbox {
                isolation: Isolation::None,
                max_threads_per_image: 1,
                threads_unsupported_reason: Some(ThreadsUnsupportedReason::UnsupportedKernel),
            },
            Err(_) => exit_immediately(EXIT_SANDBOX_FAILED),
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(unix)]
        drop(supervisor);
        let _ = EXIT_SANDBOX_FAILED;
        nsio_core::set_sandbox(Sandbox {
            isolation: Isolation::None,
            max_threads_per_image: threads,
            threads_unsupported_reason: threads_unsupported,
        });
    }

    for request in requests() {
        let response = protocol::handle(request, || send(&mut output, &[&DECODED_FRAME]));
        send(&mut output, &[&response.head, &response.data]);
    }
}

/// How many threads each image may be encoded with, and why not more than one, if so (even if
/// `requested` is 1, for `Pool.capabilities()`). With seccomp, only forked workers can start threads,
/// since the fork server supervises them, and only if the kernel supports it. Elsewhere, there's no
/// sandbox to enforce the limit, so libaom starts its own.
fn thread_limit(requested: u32, fork_server: bool) -> (u32, Option<ThreadsUnsupportedReason>) {
    #[cfg(target_os = "linux")]
    {
        if !fork_server {
            return (1, Some(ThreadsUnsupportedReason::NoForkServer));
        }
        // Before the fork server handles `SIGCHLD`.
        if !linux_sandbox::threads::probe() {
            return (1, Some(ThreadsUnsupportedReason::UnsupportedKernel));
        }
    }
    let _ = fork_server;
    (requested, None)
}

/// Exits if the parent is gone.
fn send(output: &mut impl Write, parts: &[&[u8]]) {
    let written = parts
        .iter()
        .try_for_each(|part| output.write_all(part))
        .and_then(|()| output.flush());
    if written.is_err() {
        exit_immediately(0);
    }
}

/// On Linux, the main thread reads each request after handling the last one, without another
/// thread. It doesn't need to notice stdin closing mid-request: `PR_SET_PDEATHSIG` kills the worker
/// if its parent (Node or the fork server) exits, and otherwise, the parent kills it directly.
#[cfg(target_os = "linux")]
fn requests() -> impl Iterator<Item = Vec<u8>> {
    let mut stdin = io::stdin().lock();
    std::iter::repeat_with(move || read_request(&mut stdin))
}

/// Elsewhere, a separate thread reads requests, so that the worker exits as soon as stdin closes,
/// even while it's busy. That's the only way it can notice that its parent exited (and on macOS,
/// the only way to end a forked worker after its fork server exits).
#[cfg(not(target_os = "linux"))]
fn requests() -> impl Iterator<Item = Vec<u8>> {
    let (sender, requests) = mpsc::sync_channel(0);
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            if sender.send(read_request(&mut stdin)).is_err() {
                exit_immediately(0);
            }
        }
    });
    requests.into_iter()
}

/// Exits if stdin closes.
fn read_request(stdin: &mut impl Read) -> Vec<u8> {
    let mut len = [0; 8];
    if stdin.read_exact(&mut len).is_err() {
        exit_immediately(0);
    }
    let Ok(len) = usize::try_from(u64::from_le_bytes(len)) else {
        exit_immediately(EXIT_INVALID_FRAME);
    };
    let mut request = Vec::with_capacity(len);
    match stdin.take(len as u64).read_to_end(&mut request) {
        Ok(read) if read == len => request,
        _ => exit_immediately(0),
    }
}

/// Moves stdout to a private file descriptor and points fd 1 at stderr, so that nothing else
/// (like a stray `println!` in a dependency) can corrupt responses.
#[cfg(unix)]
fn take_stdout() -> std::fs::File {
    use std::os::fd::FromRawFd;

    let fd = unsafe { libc::dup(libc::STDOUT_FILENO) };
    if fd < 0 || unsafe { libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) } < 0 {
        exit_immediately(EXIT_SANDBOX_FAILED);
    }
    // SAFETY: `fd` is a new file descriptor that nothing else owns.
    unsafe { std::fs::File::from_raw_fd(fd) }
}

#[cfg(not(unix))]
fn take_stdout() -> io::Stdout {
    io::stdout()
}

#[cfg(test)]
mod tests {
    /// `packages/nsio/native.ts` passes its `package.json`'s version, which has to match.
    #[test]
    fn version_matches_package_json() {
        let package = include_str!("../../../packages/nsio/package.json");
        let version = format!(r#""version": "{}""#, env!("CARGO_PKG_VERSION"));
        assert!(
            package.contains(&version),
            "package.json doesn't have {version}"
        );
    }
}
