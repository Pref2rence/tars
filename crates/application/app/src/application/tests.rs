#[cfg(any(target_os = "linux", target_os = "macos"))]
mod checkpoints;
mod compaction;
mod lifecycle;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mcp;
mod media;
mod multi_agent;
mod opening;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod permission;
mod permission_trust;
mod recovery;
mod repair;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod repair_write;
mod saving;
mod selector;
pub(crate) mod support;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../tests/common/workspace_http.rs"]
pub(crate) mod workspace_http;
