//! Decoding, processing, and encoding. This runs in a worker process (or a wasm instance), never in
//! the Node process itself. See `crates/worker` and `crates/wasm`.

#![deny(clippy::all)]

mod alloc;
mod c_alloc;
mod color;
mod decode;
mod encode;
mod error;
mod limits;
mod ops;
mod orientation;
mod pipeline;
pub mod protocol;
mod request;

pub use crate::alloc::{ExitOnOom, allocated_bytes, exit_immediately, set_memory_limit};
pub use crate::c_alloc::c_allocations_are_counted;
/// Loads libavif for AVIF output. The worker calls this at startup, before its sandbox is on.
/// Otherwise, it's loaded from the default location on first use.
pub use nsio_avif_encode::{Source as AvifSource, init as init_avif};
