#[path = "../common/sse.rs"]
#[allow(dead_code)]
mod sse;
#[path = "../common/tools.rs"]
#[allow(dead_code)]
mod tools;
#[path = "../../../../application/app/tests/common/workspace_http.rs"]
#[allow(dead_code)]
mod wire;

mod cli_auth;
mod cli_doctor_export_completions;
mod cli_interactive_launch;
mod cli_mcp;
mod cli_print_and_stream;
mod cli_repair;
mod cli_run;
mod cli_session;
mod cli_smoke;
mod cli_tools;
mod cli_trust;
mod cli_update;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod cli_usage;
mod configuration;
#[cfg(unix)]
mod installer_script;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod permission_cli;
#[cfg(unix)]
mod pty_folder_trust_e2e;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod rules_cli;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod workspace_tools;
