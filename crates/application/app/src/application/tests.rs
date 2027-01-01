mod ask_user;
mod background_shell;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod checkpoints;
mod claims;
mod code_execution;
mod compaction;
mod config_reopen;
mod folder_trust;
mod lifecycle;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mcp;
mod media;
mod metadata;
mod model_switch;
mod multi_agent;
mod opening;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod permission;
mod permission_trust;
mod prompt_history;
mod recovery;
mod release;
mod repair;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod repair_write;
mod saving;
mod selector;
pub(crate) mod support;
mod usage;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../tests/common/workspace_http.rs"]
pub(crate) mod workspace_http;
