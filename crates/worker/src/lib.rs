//! The parts of the worker (`main.rs`) that its integration tests use, and what they depend on.

#[cfg(target_os = "linux")]
pub mod linux_sandbox;
#[cfg(unix)]
pub mod scm_rights;
