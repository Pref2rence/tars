mod ask_user;
mod background_shell;
mod capacity;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod checkpoints;
mod claims;
mod code_execution;
mod collaboration;
mod command_status;
mod compaction;
mod config_reopen;
mod folder_trust;
mod lifecycle;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mcp;
mod media;
mod media_store;
mod metadata;
mod model_switch;
mod multi_agent;
mod opening;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod permission;
mod permission_trust;
mod progress;
mod prompt_history;
mod reasoning_effort;
mod recovery;
mod release;
mod reminder;
mod repair;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod repair_http;
mod repair_originals;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod repair_write;
mod saving;
mod selector;
mod skills;
pub(crate) mod support;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod tool_search;
mod usage;
mod workflow;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../tests/common/workspace_http.rs"]
pub(crate) mod workspace_http;
