mod ask_user;
mod background_shell;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod checkpoints;
mod claims;
mod command_status;
mod compaction;
mod folder_trust;
mod lifecycle;
mod media;
mod model_switch;
mod multi_agent;
mod opening;
mod progress;
mod prompt_history;
mod reasoning_effort;
mod recovery;
mod release;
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
mod usage;
mod workflow;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../tests/common/workspace_http.rs"]
pub(crate) mod workspace_http;
