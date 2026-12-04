mod flow;
mod http_streaming;
mod input;
mod measurements;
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
mod checkpoints_ui;
mod clarification;
mod claude_alignment;
mod code_execution;
mod command;
mod compaction;
mod ctrl_c_exit;
mod daily_ux_wave1;
mod ergonomics;
mod export_md;
mod history;
mod markdown;
mod mcp_panel;
mod media;
mod multi_agent;
mod onboarding_doctor_init;
mod prompt_cache;
mod provider;
mod sessions;
mod user_shell;
mod ux_fixes;
mod ux_polish;
mod wave3;
mod wave_a2;
mod workflow;
mod workspace_rules;
