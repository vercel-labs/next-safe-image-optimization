//! What the worker knows about its own sandbox, for capabilities requests
//! (`Pool.capabilities()`), and libaom's thread count. The worker sets it once at startup.

use std::sync::OnceLock;

use serde::Serialize;
use typeshare_annotation::typeshare;

/// How the worker is isolated, besides being a separate process (or wasm instance).
#[typeshare]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    /// seccomp filters (Linux).
    Seccomp,
    /// A wasm instance, which can only call its imports.
    Wasm,
    /// Nothing else.
    None,
}

/// Why the worker can only use one thread to encode an image.
#[typeshare]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThreadsUnsupportedReason {
    /// The wasm module can't start threads.
    Wasm,
    /// On Linux, only the fork server can supervise a worker's threads.
    NoForkServer,
    /// The kernel doesn't support seccomp's user notifications with `CONTINUE` (Linux 5.5), or
    /// seccomp at all (like QEMU's user mode emulation).
    UnsupportedKernel,
}

#[typeshare]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sandbox {
    pub isolation: Isolation,
    /// How many threads libaom may encode an image with, including the calling thread: the
    /// `maxThreadsPerImage` pool option, or 1 if the worker can't start threads. At least 1.
    pub max_threads_per_image: u32,
    /// Why the worker can only use one thread, if so (even if only one was requested).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads_unsupported_reason: Option<ThreadsUnsupportedReason>,
}

static SANDBOX: OnceLock<Sandbox> = OnceLock::new();

/// Until `set_sandbox` (in tests, and always on wasm).
const UNSET: Sandbox = if cfg!(target_family = "wasm") {
    Sandbox {
        isolation: Isolation::Wasm,
        max_threads_per_image: 1,
        threads_unsupported_reason: Some(ThreadsUnsupportedReason::Wasm),
    }
} else {
    Sandbox {
        isolation: Isolation::None,
        max_threads_per_image: 1,
        threads_unsupported_reason: None,
    }
};

/// Called once, by the worker at startup, before handling any request. Panics if it's called
/// again.
pub fn set_sandbox(sandbox: Sandbox) {
    assert!(sandbox.max_threads_per_image >= 1);
    SANDBOX.set(sandbox).expect("the sandbox is only set once");
}

pub(crate) fn sandbox() -> Sandbox {
    *SANDBOX.get().unwrap_or(&UNSET)
}
