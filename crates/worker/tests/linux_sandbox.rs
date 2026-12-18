//! Checks the memory limits and the seccomp filters in a child process (this test, run again with `SANDBOXED` set), which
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
    if std::env::var_os(SANDBOXED).is_some() {
        sandboxed();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .env(SANDBOXED, "1")
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    // Printed right before aborting, so a failed assertion can't pass (if it aborts instead of
    // unwinding).
    assert_eq!(String::from_utf8_lossy(&output.stdout), "checked\n");
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGSYS),
        "the child exited with {}",
        output.status
    );
}

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
fn sandboxed() -> ! {
    use std::fs::File;
    use std::ptr;

    use libc::{
        MAP_ANONYMOUS, MAP_GROWSDOWN, MAP_HUGETLB, MAP_NORESERVE, MAP_PRIVATE, MAP_SHARED,
        MAP_SHARED_VALIDATE, MAP_STACK, PROT_NONE, PROT_READ, PROT_WRITE,
    };
    use nsio_worker::linux_sandbox::{
        compile_filters, enable, limit_address_space, limit_process_memory,
    };

    const MIB: usize = 1024 * 1024;
    const LIMIT: usize = 64 * MIB;
    const WRITE: i32 = PROT_READ | PROT_WRITE;

    let open = || File::open("/").map(drop).map_err(|err| err.raw_os_error());
    let map = |len, prot, flags, fd| {
        let map = unsafe { libc::mmap(ptr::null_mut(), len, prot, flags, fd, 0) };
        if map == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().raw_os_error());
        }
        unsafe { libc::munmap(map, len) };
        Ok(())
    };
    let anonymous = |len, prot, flags| map(len, prot, flags | MAP_ANONYMOUS, -1);

    // The memory limits alone, like a worker whose filters failed to install: mappings that
    // `RLIMIT_DATA` doesn't count still can't exceed the limit by much.
    limit_process_memory(LIMIT as u64).unwrap();
    limit_address_space(LIMIT as u64).unwrap();
    assert_eq!(anonymous(MIB, WRITE, MAP_PRIVATE), Ok(()));
    assert_eq!(anonymous(MIB, WRITE, MAP_SHARED), Ok(()));
    for (prot, flags) in [
        (WRITE, MAP_PRIVATE),
        (WRITE, MAP_SHARED),
        (WRITE, MAP_PRIVATE | MAP_GROWSDOWN),
        // Reading these only maps the zero page, but through page tables that nothing counts.
        (PROT_READ, MAP_PRIVATE | MAP_NORESERVE),
        (PROT_NONE, MAP_PRIVATE | MAP_NORESERVE),
    ] {
        assert_eq!(
            anonymous(4 * LIMIT, prot, flags),
            Err(Some(libc::ENOMEM)),
            "prot {prot:#x}, flags {flags:#x}"
        );
    }

    assert_eq!(open(), Ok(()));
    enable(&compile_filters().unwrap()).unwrap();
    assert_eq!(open(), Err(Some(libc::EPERM)));

    // What allocators map (glibc's thread stacks and arenas use the extra flags).
    assert_eq!(anonymous(MIB, WRITE, MAP_PRIVATE), Ok(()));
    assert_eq!(
        anonymous(MIB, PROT_NONE, MAP_PRIVATE | MAP_NORESERVE | MAP_STACK),
        Ok(())
    );
    for flags in [
        MAP_SHARED,
        MAP_SHARED_VALIDATE,
        MAP_PRIVATE | MAP_GROWSDOWN,
        MAP_PRIVATE | MAP_HUGETLB,
    ] {
        assert_eq!(
            anonymous(MIB, WRITE, flags),
            Err(Some(libc::EPERM)),
            "flags {flags:#x}"
        );
    }
    // A file (stdin).
    assert_eq!(map(MIB, PROT_READ, MAP_PRIVATE, 0), Err(Some(libc::EPERM)));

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
