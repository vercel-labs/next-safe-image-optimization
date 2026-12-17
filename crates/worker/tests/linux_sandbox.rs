//! Checks the seccomp filters in child processes (this test, run again with `SANDBOXED` set), which
//! `abort` kills. It runs without the test harness, so the child doesn't run any other tests, and
//! is single-threaded, like the worker.

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
fn main() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    const SANDBOXED: &str = "NSIO_TEST_SANDBOXED";
    if let Some(threads) = std::env::var_os(SANDBOXED) {
        sandboxed(threads == "threads");
    }
    for mode in ["single", "threads"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .env(SANDBOXED, mode)
            .stderr(Stdio::inherit())
            .output()
            .unwrap();
        // Printed right before aborting, so a failed assertion can't pass (if it aborts instead of
        // unwinding).
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "checked\n",
            "{mode}"
        );
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGSYS),
            "the {mode} child exited with {}",
            output.status
        );
    }
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
fn sandboxed(allow_threads: bool) -> ! {
    use std::fs::File;
    use std::thread;

    use nsio_worker::linux_sandbox::{compile_filters, enable};

    let open = || File::open("/").map(drop).map_err(|err| err.raw_os_error());
    let spawn_thread = || {
        thread::Builder::new()
            .spawn(|| 42)
            .map(|t| t.join().unwrap())
    };
    let errno = |result: libc::c_long| {
        assert_eq!(result, -1);
        std::io::Error::last_os_error().raw_os_error()
    };
    assert_eq!(open(), Ok(()));
    enable(&compile_filters(allow_threads).unwrap()).unwrap();
    assert_eq!(open(), Err(Some(libc::EPERM)));

    if allow_threads {
        assert_eq!(spawn_thread().unwrap(), 42);
        // glibc falls back to `clone` on `ENOSYS`.
        let clone3 = unsafe { libc::syscall(libc::SYS_clone3, std::ptr::null::<u8>(), 0) };
        assert_eq!(errno(clone3), Some(libc::ENOSYS));
    } else {
        assert!(spawn_thread().is_err());
    }
    // Starting a process (`clone` without `CLONE_THREAD`) is never allowed.
    let fork = unsafe { libc::syscall(libc::SYS_clone, libc::SIGCHLD, 0, 0, 0, 0) };
    assert_eq!(errno(fork), Some(libc::EPERM));

    println!("checked");
    std::process::abort();
}

#[cfg(not(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
)))]
fn main() {}
