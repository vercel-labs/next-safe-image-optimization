//! `libnsio_thread_shim.so`: replaces glibc's `pthread_create` and `pthread_join` in the worker, so
//! that libaom (in the system's libavif) runs its threads on ones the worker started before its
//! seccomp filters, which block `clone` (see `crates/worker/src/thread_pool.rs`).
//!
//! `packages/nsio/native.ts` preloads it (`LD_PRELOAD`) into glibc Linux workers when the pool's
//! `maxThreadsPerImage` is above 1, which puts it before glibc in symbol lookup for every object,
//! including libraries loaded later with `RTLD_LOCAL` (like libavif's libaom). Until the worker
//! calls [`nsio_thread_shim_install`], both functions forward to glibc's (the next definition), so
//! the worker (which starts its pool with them) and the fork server work as without it. Afterwards,
//! they always call the worker's.
//!
//! It has no allocations, or state other than the installed functions. It isn't `no_std`: a
//! `no_std` `cdylib` leaves `rust_eh_personality` undefined (`core` is built with unwinding), and
//! defining it here would export it to the worker. With std, it's about 64 KiB. Its exports are
//! only the `#[no_mangle]` functions: rustc gives the linker a version script for a `cdylib`, which
//! zig's linker (CI's) honors for shared libraries (but not for executables, which is why this
//! isn't in the worker).

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod shim {
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use libc::{pthread_attr_t, pthread_t};

    type StartRoutine = extern "C" fn(*mut c_void) -> *mut c_void;
    type CreateFn = unsafe extern "C" fn(
        *mut pthread_t,
        *const pthread_attr_t,
        StartRoutine,
        *mut c_void,
    ) -> c_int;
    type JoinFn = unsafe extern "C" fn(pthread_t, *mut *mut c_void) -> c_int;

    /// The worker's, or 0 until it installs them.
    static CREATE: AtomicUsize = AtomicUsize::new(0);
    static JOIN: AtomicUsize = AtomicUsize::new(0);

    /// Installs the worker's replacements, if `version` (the worker's `CARGO_PKG_VERSION`) is the
    /// same as this library's, and returns whether it did. Once they're installed, they can't be
    /// replaced (it returns false).
    ///
    /// # Safety
    ///
    /// `version` must be a C string, and the functions must behave like glibc's.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn nsio_thread_shim_install(
        version: *const c_char,
        create: CreateFn,
        join: JoinFn,
    ) -> bool {
        // SAFETY: the caller passes a C string.
        let version = unsafe { CStr::from_ptr(version) };
        if version.to_bytes() != env!("CARGO_PKG_VERSION").as_bytes() {
            return false;
        }
        // `pthread_join` can't be called on a thread before `pthread_create` has returned it, so
        // installing `JOIN` first means a pool thread is never passed to glibc's.
        if JOIN
            .compare_exchange(0, join as usize, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        CREATE.store(create as usize, Ordering::SeqCst);
        true
    }

    /// The next definition after this one (glibc's), looked up once.
    fn next(cache: &AtomicUsize, name: &CStr) -> usize {
        let mut address = cache.load(Ordering::Relaxed);
        if address == 0 {
            // SAFETY: just a lookup.
            address = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) } as usize;
            cache.store(address, Ordering::Relaxed);
        }
        address
    }

    /// # Safety
    ///
    /// The same as glibc's.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn pthread_create(
        thread: *mut pthread_t,
        attr: *const pthread_attr_t,
        start: StartRoutine,
        arg: *mut c_void,
    ) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let address = match CREATE.load(Ordering::SeqCst) {
            0 => next(&NEXT, c"pthread_create"),
            installed => installed,
        };
        if address == 0 {
            return libc::EAGAIN;
        }
        // SAFETY: the worker's replacement or glibc's, which have this signature, with the
        // caller's arguments.
        unsafe { std::mem::transmute::<usize, CreateFn>(address)(thread, attr, start, arg) }
    }

    /// # Safety
    ///
    /// The same as glibc's.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn pthread_join(thread: pthread_t, result: *mut *mut c_void) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let address = match JOIN.load(Ordering::SeqCst) {
            0 => next(&NEXT, c"pthread_join"),
            installed => installed,
        };
        if address == 0 {
            return libc::ESRCH;
        }
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, JoinFn>(address)(thread, result) }
    }
}
