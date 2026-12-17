mod flow;
mod http_streaming;
mod input;
mod support;

#[path = "../../../cli/tests/common/tools.rs"]
#[allow(dead_code)] // Shared HTTP and tool reply fixture for several test modules.
mod wire;

mod navigation;

mod repair;
mod startup;
mod streaming;

mod thinking;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod tools;

mod approval;
mod clarification;
mod command;
mod compaction;
mod ctrl_c_exit;
mod history;
mod markdown;
mod mcp_panel;
mod onboarding_doctor_init;
mod provider;
mod sessions;
mod user_shell;
mod web_search;
mod workflow;
mod workspace_rules;
