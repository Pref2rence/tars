#[path = "../common/sse.rs"]
#[allow(dead_code)]
mod sse;
#[path = "../common/tools.rs"]
#[allow(dead_code)]
mod tools;
#[path = "../../../../application/app/tests/common/workspace_http.rs"]
#[allow(dead_code)]
mod wire;

mod cli_acp;
mod cli_auth;
mod cli_mcp;
mod cli_print_and_stream;
mod cli_repair;
mod cli_run;
mod cli_session;
mod cli_smoke;
mod configuration;
#[cfg(unix)]
mod installer_script;
#[cfg(unix)]
mod pty_folder_trust_e2e;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod rules_cli;
