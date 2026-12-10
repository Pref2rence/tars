#[path = "../common/mod.rs"]
mod common;
#[path = "../common/workspace_http.rs"]
#[allow(dead_code)]
mod workspace_http;

mod application;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod command_status;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod compaction_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod multi_agent_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod multimodal_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod prelude_wire;
mod prompt_cache;
mod session_admission;
mod session_consumer;
mod session_execution;
mod session_metadata;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod system_reminder_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod workspace_binding;
