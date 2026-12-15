#[path = "../common/workspace_http.rs"]
#[allow(dead_code)]
mod workspace_http;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod compaction_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod multi_agent_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod multimodal_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod prelude_wire;
mod prompt_cache;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod system_reminder_wire;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod workspace_binding;
