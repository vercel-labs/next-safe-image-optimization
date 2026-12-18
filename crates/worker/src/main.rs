//! The worker process. The JS wrapper (`packages/nsio/native.ts`) spawns it with the arguments
//! `<version> <parent pid> <memory limit in bytes (the pool's limitMemoryBytes), or 0> [flags]`, an empty environment, and pipes
//! for stdin and stdout. On unix, it instead spawns it once as a fork server (`--fork-server`), which
//! forks workers with the same setup, except that stdin and stdout are a Unix socket (see
//! `fork_server.rs`). The only environment variables it may get are
//! `NEXT_SAFE_IMAGE_OPTIMIZATION_DANGEROUSLY_IGNORE_SECCOMP_FAILURES=1`, which runs workers without
//! seccomp filters if installing them fails (like under QEMU's user mode emulation), instead of
//! exiting, and `NEXT_SAFE_IMAGE_OPTIMIZATION_DANGEROUSLY_IGNORE_RLIMIT_FAILURES=1` (unix), which
//! does the same for the resource limits: the memory limit's (Linux) and `RLIMIT_CPU`.
//!
//! The flags are `--fork-server`, `--cgroup <path>` (Linux, a cgroup to move into, from the
//! `cgroup` pool option), and where to load libavif from (for AVIF output), from
//! environment variables that `native.ts` reads: `--disable-libavif`, `--disable-libavif-homebrew`
//! (macOS), and `--libavif-path <path>`.
//!
//! Requests arrive on stdin as `[u64 LE length][request]`, and responses are written to stdout,
//! after `DECODED_FRAME` for transforms (see `nsio_core::protocol`). The worker handles one request
//! at a time, and never outlives its parent: on Linux, `PR_SET_PDEATHSIG` kills it when the parent
//! exits, even mid-request, and it only notices stdin closing between requests. `PR_SET_PDEATHSIG`
//! isn't cross-platform, so on macOS and Windows a reader thread instead watches for stdin closing
//! and exits the process as soon as it does, even mid-request (see `requests`).
//!
//! The seccomp filters (Linux) are installed after reading the first request, but before handling
//! it, so that the worker can first apply the request's CPU time limit (`cpu_limit.rs`), since the
//! filters block `setrlimit`. Reading only copies bytes into a buffer: nothing parses the input
//! until the filters are on, and the options JSON comes from the trusted JS wrapper.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
#[cfg(not(target_os = "linux"))]
use std::sync::mpsc;
#[cfg(not(target_os = "linux"))]
use std::thread;

use nsio_core::protocol::{
    self, DECODED_FRAME, EXIT_INVALID_FRAME, EXIT_SANDBOX_FAILED, EXIT_VERSION_MISMATCH,
};
use nsio_core::{AvifSource, exit_immediately};
#[cfg(unix)]
use nsio_worker::cpu_limit;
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
            // First, so that the cgroup counts everything allocated from here on. The fork server
            // doesn't get one: each `spawn` message has its worker's.
            #[cfg(target_os = "linux")]
            Some("--cgroup") => {
                let joined = args
                    .next()
                    .is_some_and(|path| linux_sandbox::join_cgroup(path.as_ref()).is_ok());
                if !joined {
                    exit_immediately(EXIT_SANDBOX_FAILED);
                }
            }
            // The parent is trusted, and passes the same version, so this is a bug.
            _ => exit_immediately(EXIT_INVALID_FRAME),
        }
    }

    // On Linux, `RLIMIT_DATA` enforces the limit (for the C libraries and libavif too, with
    // `RLIMIT_AS` below for mappings that it doesn't count), and elsewhere (or with the `force-count-allocations` feature, too), `ExitOnOom` does. Forked
    // workers inherit both.
    nsio_core::set_memory_limit(memory_limit);
    // Read before forking, because the fork server clears its environment.
    #[cfg(unix)]
    let ignore_rlimit_failures =
        std::env::var_os("NEXT_SAFE_IMAGE_OPTIMIZATION_DANGEROUSLY_IGNORE_RLIMIT_FAILURES")
            .is_some_and(|value| value == "1");
    #[cfg(target_os = "linux")]
    if memory_limit > 0
        && linux_sandbox::limit_process_memory(memory_limit).is_err()
        && !ignore_rlimit_failures
    {
        exit_immediately(EXIT_SANDBOX_FAILED);
    }

    #[cfg(target_os = "linux")]
    linux_sandbox::exit_with_parent(parent);
    #[cfg(not(target_os = "linux"))]
    let _ = parent;

    // Before forking, so that forked workers share the compiled filter, and because the fork server
    // clears its environment.
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )
    ))]
    let (filters, ignore_seccomp_failures) = (
        linux_sandbox::compile_filters().unwrap_or_else(|_| exit_immediately(EXIT_SANDBOX_FAILED)),
        std::env::var_os("NEXT_SAFE_IMAGE_OPTIMIZATION_DANGEROUSLY_IGNORE_SECCOMP_FAILURES")
            .is_some_and(|value| value == "1"),
    );

    // Before forking, so once per fork server.
    if !nsio_core::c_allocations_are_shimmed() {
        exit_immediately(EXIT_SANDBOX_FAILED);
    }

    // Before forking, so that forked workers inherit the library, and before the sandbox, which
    // doesn't allow opening it. If it fails, AVIF output is unsupported (the error is reported by
    // capabilities requests, and AVIF transforms).
    nsio_core::init_avif(avif);

    // After everything that's mapped at startup (like libavif), since it's relative to that, and
    // before forking, so that forked workers inherit it.
    #[cfg(target_os = "linux")]
    if memory_limit > 0
        && linux_sandbox::limit_address_space(memory_limit).is_err()
        && !ignore_rlimit_failures
    {
        exit_immediately(EXIT_SANDBOX_FAILED);
    }

    #[cfg(unix)]
    if fork_server {
        let server = std::process::id();
        fork_server::serve();
        // Now in a forked worker, which doesn't inherit `PR_SET_PDEATHSIG`.
        #[cfg(target_os = "linux")]
        linux_sandbox::exit_with_parent(Some(server));
        #[cfg(not(target_os = "linux"))]
        let _ = server;
    }
    #[cfg(not(unix))]
    let _ = fork_server;

    let mut output = take_stdout();

    // Run once before handling the first request (see the module doc). The JS wrapper only sends a
    // CPU time limit when `replaceWorkerAfter` is 1, so later requests never have one.
    let mut sandbox = Some(move |request: &protocol::ParsedRequest| {
        #[cfg(unix)]
        if let Some(ms) = request.cpu_time_limit_ms()
            && cpu_limit::limit_cpu_time(ms).is_err()
            && !ignore_rlimit_failures
        {
            exit_immediately(EXIT_SANDBOX_FAILED);
        }
        #[cfg(not(unix))]
        let _ = request;

        #[cfg(all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        ))]
        if linux_sandbox::enable(&filters).is_err() && !ignore_seccomp_failures {
            exit_immediately(EXIT_SANDBOX_FAILED);
        }
    });

    for request in requests() {
        let request = protocol::parse_request(request);
        if let Some(sandbox) = sandbox.take() {
            sandbox(&request);
        }
        let response = protocol::handle(request, || send(&mut output, &[&DECODED_FRAME]));
        send(&mut output, &[&response.head, &response.data]);
    }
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
