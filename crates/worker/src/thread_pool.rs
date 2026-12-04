//! Threads for libaom (in the system's libavif) to encode on, started before the seccomp filters,
//! which block `clone`. So the kernel limits a worker to these threads, even if it's compromised.
//!
//! libaom starts its threads with `pthread_create`, and waits for them with `pthread_join`.
//! `packages/nsio/native.ts` preloads `libnsio_thread_shim.so` (`crates/thread-shim`) into the
//! worker, which defines both before glibc in symbol lookup, and calls glibc's until [`start`]
//! installs [`create`] and [`join`] in it. [`create`] runs the thread's function on an idle pool
//! thread (or fails with `EAGAIN`) and returns that thread's real handle, so that other functions
//! taking it (like libaom's `pthread_setname_np`) still work. [`join`] waits for the function to
//! return, and makes the thread idle again.
//!
//! libaom (3.x) doesn't use `pthread_detach`, `pthread_exit`, or `pthread_cancel`, so these aren't
//! replaced. A pool thread that called `pthread_exit` would exit, and joining it would hang until
//! the request times out. If a library calls glibc's `pthread_create` some other way (like through
//! `dlsym`), seccomp makes it fail.
//!
//! Only on glibc: static musl workers can't load libavif (or the shim).

use std::ffi::{c_char, c_int, c_void};
use std::io;
use std::os::unix::thread::JoinHandleExt;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use libc::{pthread_attr_t, pthread_t};

/// The same as `libc::pthread_create`'s.
type StartRoutine = extern "C" fn(*mut c_void) -> *mut c_void;

/// Each thread's stack. glibc's default (from `RLIMIT_STACK`, usually 8 MiB) is what libaom asks
/// for, but it encodes with far less (64 KiB at every effort, measured with libaom 3.12), and
/// stacks count against `RLIMIT_DATA`.
const STACK_BYTES: usize = 1024 * 1024;

enum State {
    Idle,
    /// Launched, but not picked up yet.
    Launched(StartRoutine, *mut c_void),
    Running,
    Finished(*mut c_void),
}

// SAFETY: the pointers are only passed to (and returned from) the thread's function, on another
// thread, like `pthread_create` does.
unsafe impl Send for State {}

struct Slot {
    state: Mutex<State>,
    changed: Condvar,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Workers abort on panic, so a lock is never poisoned.
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(|err| err.into_inner())
    }

    fn run(&self) -> ! {
        let mut state = self.lock();
        loop {
            if let State::Launched(start, arg) = *state {
                *state = State::Running;
                drop(state);
                let result = start(arg);
                state = self.lock();
                *state = State::Finished(result);
                self.changed.notify_all();
            }
            state = self.wait(state);
        }
    }
}

pub struct ThreadPool {
    threads: Box<[(pthread_t, &'static Slot)]>,
}

impl ThreadPool {
    /// Starts `threads` threads, which run until the process exits.
    pub fn spawn(threads: usize) -> io::Result<Self> {
        let threads = (0..threads)
            .map(|_| {
                let slot: &'static Slot = Box::leak(Box::new(Slot {
                    state: Mutex::new(State::Idle),
                    changed: Condvar::new(),
                }));
                let thread =
                    std::thread::Builder::new()
                        .stack_size(STACK_BYTES)
                        .spawn(move || {
                            slot.run();
                        })?;
                // Dropping the `JoinHandle` detaches the thread.
                Ok((thread.as_pthread_t(), slot))
            })
            .collect::<io::Result<_>>()?;
        Ok(Self { threads })
    }

    /// Runs `start(arg)` on an idle thread, and returns its handle, or `None` if they're all busy.
    fn launch(&self, start: StartRoutine, arg: *mut c_void) -> Option<pthread_t> {
        self.threads.iter().find_map(|&(handle, slot)| {
            let mut state = slot.lock();
            if !matches!(*state, State::Idle) {
                return None;
            }
            *state = State::Launched(start, arg);
            slot.changed.notify_all();
            Some(handle)
        })
    }

    /// Waits for the function launched on `handle` to return, and returns its result.
    fn join(&self, handle: pthread_t) -> Result<*mut c_void, c_int> {
        let Some(&(_, slot)) = self.threads.iter().find(|&&(h, _)| h == handle) else {
            return Err(libc::ESRCH);
        };
        let mut state = slot.lock();
        loop {
            match *state {
                // Not launched, or already joined (undefined behavior with glibc's).
                State::Idle => return Err(libc::EINVAL),
                State::Finished(result) => {
                    *state = State::Idle;
                    return Ok(result);
                }
                State::Launched(..) | State::Running => state = slot.wait(state),
            }
        }
    }
}

static POOL: OnceLock<ThreadPool> = OnceLock::new();

/// Starts `threads` threads, and installs [`create`] and [`join`] in the preloaded shim. Returns
/// false (without starting any) if the shim isn't loaded. Must be called before the seccomp filters
/// are installed, and at most once.
pub fn start(threads: usize) -> io::Result<bool> {
    type Install = unsafe extern "C" fn(
        *const c_char,
        extern "C" fn(*mut pthread_t, *const pthread_attr_t, StartRoutine, *mut c_void) -> c_int,
        extern "C" fn(pthread_t, *mut *mut c_void) -> c_int,
    ) -> bool;
    // SAFETY: just a lookup.
    let install = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"nsio_thread_shim_install".as_ptr()) };
    if install.is_null() {
        return Ok(false);
    }
    // SAFETY: the shim's function, which has this signature.
    let install = unsafe { std::mem::transmute::<*mut c_void, Install>(install) };
    POOL.set(ThreadPool::spawn(threads)?)
        .map_err(|_| io::Error::other("the thread pool was already started"))?;
    let version = concat!(env!("CARGO_PKG_VERSION"), "\0");
    // SAFETY: a C string, and the functions behave like glibc's.
    if !unsafe { install(version.as_ptr().cast(), create, join) } {
        return Err(io::Error::other(
            "the thread shim is from another version, or was already installed",
        ));
    }
    Ok(true)
}

/// Replaces `pthread_create` (see the module's docs).
extern "C" fn create(
    thread: *mut pthread_t,
    _attr: *const pthread_attr_t,
    start: StartRoutine,
    arg: *mut c_void,
) -> c_int {
    // The attributes (like the stack size) are ignored.
    match POOL.get().and_then(|pool| pool.launch(start, arg)) {
        Some(handle) => {
            // SAFETY: the caller passes a writable `pthread_t`, like glibc's requires.
            unsafe { *thread = handle };
            0
        }
        None => libc::EAGAIN,
    }
}

/// Replaces `pthread_join` (see the module's docs).
extern "C" fn join(thread: pthread_t, result: *mut *mut c_void) -> c_int {
    let Some(pool) = POOL.get() else {
        return libc::ESRCH;
    };
    match pool.join(thread) {
        Ok(value) => {
            if !result.is_null() {
                // SAFETY: the caller passes a writable pointer, or null, like glibc's requires.
                unsafe { *result = value };
            }
            0
        }
        Err(code) => code,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn int(n: usize) -> *mut c_void {
        std::ptr::without_provenance_mut(n)
    }

    extern "C" fn double(arg: *mut c_void) -> *mut c_void {
        int(arg.addr() * 2)
    }

    #[test]
    fn runs_and_reuses_threads() {
        let pool = ThreadPool::spawn(2).unwrap();
        for _ in 0..3 {
            let a = pool.launch(double, int(1)).unwrap();
            let b = pool.launch(double, int(2)).unwrap();
            assert_ne!(a, b);
            assert!(pool.launch(double, int(3)).is_none(), "the pool is full");
            assert_eq!(pool.join(b), Ok(int(4)));
            assert_eq!(pool.join(a), Ok(int(2)));
        }
    }

    #[test]
    fn runs_in_parallel() {
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn wait_for_both(_: *mut c_void) -> *mut c_void {
            STARTED.fetch_add(1, Ordering::SeqCst);
            while STARTED.load(Ordering::SeqCst) < 2 {
                std::hint::spin_loop();
            }
            std::ptr::null_mut()
        }
        let pool = ThreadPool::spawn(2).unwrap();
        let a = pool.launch(wait_for_both, std::ptr::null_mut()).unwrap();
        let b = pool.launch(wait_for_both, std::ptr::null_mut()).unwrap();
        assert_eq!(pool.join(a), Ok(std::ptr::null_mut()));
        assert_eq!(pool.join(b), Ok(std::ptr::null_mut()));
    }

    #[test]
    fn other_handles() {
        let pool = ThreadPool::spawn(1).unwrap();
        let (handle, _) = pool.threads[0];
        assert_eq!(pool.join(handle), Err(libc::EINVAL), "not launched");
        assert_eq!(pool.join(unsafe { libc::pthread_self() }), Err(libc::ESRCH));
    }

    #[test]
    fn empty() {
        let pool = ThreadPool::spawn(0).unwrap();
        assert!(pool.launch(double, std::ptr::null_mut()).is_none());
    }
}
