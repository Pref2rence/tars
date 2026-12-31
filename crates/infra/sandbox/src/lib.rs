//! Platform-independent sandbox policy, backend selection and process control.
//!
//! A [`Sandbox`] is opened once for a bound tool. Opening probes the platform
//! backend and records its capability report; every launch is checked against
//! that report before a command is built, and a policy the backend cannot
//! enforce is rejected instead of falling back to an unsandboxed process.
//!
//! macOS uses Seatbelt (`/usr/bin/sandbox-exec`), Linux uses Bubblewrap
//! (`bwrap` + cBPF `--seccomp`), and Windows uses MXC (`mxc-sdk`, PSEC,
//! Win11 24H2 / Server 2025 build 26100+). Other platforms fail closed.
//!
//! Seatbelt has no PID namespace. The backend starts every command in its own
//! process group and [`ProcessTree`] kills that group after a soft grace
//! period. A descendant that starts a new session or process group can leave
//! the group; that residual is reported as a partial descendant-lifecycle
//! capability. Linux Bubblewrap isolates commands in a PID namespace with
//! `--die-with-parent`, so descendants cannot escape lifecycle cleanup.
//!
//! This package is a TARS-internal library with no internal or Causa
//! dependencies. `tars-tools`, `tars-config`, and `tars-app` consume it directly,
//! and `tars-app` re-exports it. The `test-support` feature adds explicit test
//! seams; normal and release builds do not include them.
#![deny(unsafe_code)]
#![deny(missing_docs)]

mod backend;
#[cfg(any(target_os = "linux", test))]
mod bwrap;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows", test))]
mod credentials;
#[cfg(target_os = "windows")]
mod mxc;
#[cfg(any(target_os = "windows", test))]
#[path = "mxc/policy.rs"]
mod mxc_policy;
mod policy;
mod process;
#[cfg(target_os = "macos")]
mod seatbelt;
mod status;
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod unavailable;

pub use backend::{
    BackendId, BackendReport, Capability, Launch, LazySandbox, Limitation, Sandbox, SandboxError,
    SandboxUnavailable, SandboxedCommand,
};
pub use policy::{NetworkAccess, ReadScope, SandboxPolicy, SandboxPolicyError};
pub use process::{ProcessTree, exit_status_code};
pub use status::SandboxStatus;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
mod status_tests;
#[cfg(test)]
mod tests;
