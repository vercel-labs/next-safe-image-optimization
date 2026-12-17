//! Checks that `limit_cpu_time` kills a spinning child process (with `SIGKILL` on Linux). Re-runs
//! this test binary with `LIMITED` set, without the test harness so the child doesn't run other
//! tests.

#[cfg(unix)]
fn main() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    const LIMITED: &str = "NSIO_TEST_CPU_LIMITED";
    if std::env::var_os(LIMITED).is_some() {
        limited();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .env(LIMITED, "1")
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "checked\n");
    // On non-Linux unix (e.g. macOS), the kernel may send `SIGXCPU` instead, whose default action
    // also kills the process.
    let signal = output.status.signal();
    assert!(
        signal.is_some() && (!cfg!(target_os = "linux") || signal == Some(libc::SIGKILL)),
        "the child exited with {}",
        output.status
    );
}

#[cfg(unix)]
fn limited() -> ! {
    nsio_worker::cpu_limit::limit_cpu_time(1).unwrap();
    // Like the worker, the limit is set before its seccomp filters.
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )
    ))]
    {
        use nsio_worker::linux_sandbox::{compile_filters, enable};
        enable(&compile_filters(false).unwrap()).unwrap();
    }
    println!("checked");
    loop {
        std::hint::black_box(());
    }
}

#[cfg(not(unix))]
fn main() {}
