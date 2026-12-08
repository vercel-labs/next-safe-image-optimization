//! Checks the seccomp filters in a child process (this test, run again with `SANDBOXED` set), which
//! `abort` kills. It runs without the test harness, so the child doesn't run any other tests, and
//! is single-threaded, like the worker. With `SANDBOXED=threads`, the child also has a supervisor
//! for its threads (a process it forks, like the fork server).

fn main() {
    #[cfg(target_os = "linux")]
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::thread;

    use nsio_worker::linux_sandbox::threads::{self as supervised, Supervisor, receive_fd};
    use nsio_worker::linux_sandbox::{compile_filters, enable};

    const SANDBOXED: &str = "NSIO_TEST_SANDBOXED";

    /// Including the main thread.
    const MAX_THREADS: u32 = 3;

    pub fn main() {
        match std::env::var(SANDBOXED).as_deref() {
            Ok("threads") => sandboxed(true),
            Ok(_) => sandboxed(false),
            Err(_) => {}
        }
        for mode in ["single", "threads"] {
            let output = Command::new(std::env::current_exe().unwrap())
                .env(SANDBOXED, mode)
                .stderr(Stdio::inherit())
                .output()
                .unwrap();
            // Printed right before aborting, so a failed assertion can't pass (if it aborts instead
            // of unwinding).
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.ends_with("checked\n"), "{mode}: {stdout:?}");
            print!("{mode}: {stdout}");
            assert_eq!(
                output.status.signal(),
                Some(libc::SIGSYS),
                "{mode}: the child exited with {}",
                output.status
            );
        }
    }

    fn sandboxed(threads: bool) -> ! {
        let open = || File::open("/").map(drop).map_err(|err| err.raw_os_error());
        assert_eq!(open(), Ok(()));
        let filters = compile_filters().unwrap();
        if !threads {
            enable(&filters, None).unwrap();
            assert_eq!(open(), Err(Some(libc::EPERM)));
            assert_eq!(
                thread::Builder::new()
                    .spawn(|| {})
                    .map(drop)
                    .map_err(|err| err.raw_os_error()),
                Err(Some(libc::EPERM)),
            );
            println!("checked");
            std::process::abort();
        }

        assert!(
            supervised::probe(),
            "the kernel can't supervise threads (before Linux 5.5?)"
        );
        let (ours, theirs) = UnixStream::pair().unwrap();
        match unsafe { libc::fork() } {
            0 => {
                drop(theirs);
                supervise(&ours)
            }
            -1 => panic!("fork failed"),
            _ => drop(ours),
        }
        enable(&filters, Some(&theirs)).unwrap();
        drop(theirs);
        assert_eq!(open(), Err(Some(libc::EPERM)));

        // Up to the limit, each thread waiting until it's told to exit.
        let mut running = Vec::new();
        let spawn = || {
            let (exit, wait) = mpsc::channel::<()>();
            thread::Builder::new()
                .spawn(move || {
                    let _ = wait.recv();
                })
                .map(|thread| (thread, exit))
                .map_err(|err| err.raw_os_error())
        };
        for _ in 1..MAX_THREADS {
            running.push(spawn().expect("a thread within the limit"));
        }
        assert_eq!(spawn().map(drop), Err(Some(libc::EAGAIN)));
        // Exiting threads make room for new ones (like libaom's alpha encoder, after the color
        // one's).
        for (thread, exit) in running.drain(..) {
            drop(exit);
            thread.join().unwrap();
        }
        for _ in 1..MAX_THREADS {
            running.push(spawn().expect("a thread after the others exited"));
        }
        assert_eq!(spawn().map(drop), Err(Some(libc::EAGAIN)));
        for (thread, exit) in running.drain(..) {
            drop(exit);
            thread.join().unwrap();
        }

        // `fork` (`clone` without `CLONE_THREAD`) isn't allowed, and `clone3` fails with `ENOSYS`,
        // so that glibc falls back to `clone`.
        assert_eq!(unsafe { libc::fork() }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
        let clone3 = unsafe { libc::syscall(libc::SYS_clone3, std::ptr::null::<u8>(), 0) };
        assert_eq!(clone3, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ENOSYS)
        );

        println!("checked");
        std::process::abort();
    }

    /// The supervisor's process, which exits with the sandboxed one.
    fn supervise(socket: &UnixStream) -> ! {
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
        let listener = receive_fd(socket).unwrap().expect("a listener");
        let mut supervisor = Supervisor::new(listener, MAX_THREADS);
        loop {
            let mut fd = libc::pollfd {
                fd: supervisor.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fd, 1, -1) } < 0 {
                continue;
            }
            if fd.revents & libc::POLLIN != 0 {
                supervisor.handle().unwrap();
            } else if fd.revents != 0 {
                unsafe { libc::_exit(0) };
            }
        }
    }
}
