//! MCP server configuration and one-shot connection testing (`tars mcp`).

mod parse;

pub(in crate::cli) use parse::{HELP, McpCommand};

use super::configuration::{self, CliError};
use super::io::{failure, output};
use serde_json::json;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use tars_config::{
    ConfiguredMcpServerEntry, list_configured_mcp_servers, remove_mcp_server,
    resolve_mcp_config_path, upsert_mcp_server,
};
use tars_extensions::mcp::McpServerStatus;
use tars_extensions::mcp::McpTransport;
use tars_extensions::mcp::test_mcp_server_connection;
use tars_governance::escape_untrusted_text;
use tars_kernel::definition::{McpApproval, McpServerConfig};

fn load_config_and_path(
    config_flag: Option<&OsString>,
) -> Result<(tars_config::Config, PathBuf), CliError> {
    let mut values: HashMap<&'static str, &OsString> = HashMap::new();
    if let Some(path) = config_flag {
        values.insert("--config", path);
    }
    let config = configuration::load(&values, false)?;
    let path =
        resolve_mcp_config_path(&config).map_err(|err| CliError::configuration(err.to_string()))?;
    Ok((config, path))
}

fn approval_str(approval: McpApproval) -> &'static str {
    match approval {
        McpApproval::Prompt => "prompt",
        McpApproval::Writes => "writes",
        McpApproval::Approve => "approve",
    }
}

pub(super) fn run(command: McpCommand) -> ExitCode {
    match command {
        McpCommand::Help(text) => output(text),
        McpCommand::List {
            config,
            no_config,
            json,
        } => run_list(config.as_ref(), no_config, json),
        McpCommand::Add {
            server,
            config,
            json,
        } => run_add(*server, config.as_ref(), json),
        McpCommand::Remove { id, config, json } => run_remove(&id, config.as_ref(), json),
        McpCommand::Test {
            id,
            workspace,
            config,
            json,
        } => run_test(&id, workspace.as_deref(), config.as_ref(), json),
    }
}

fn run_list(config_flag: Option<&OsString>, no_config: bool, json_output: bool) -> ExitCode {
    if no_config {
        if json_output {
            return output(&format!(
                "{}\n",
                json!({
                    "config_path": null,
                    "disabled": true,
                    "servers": [],
                })
            ));
        }
        return output("MCP configuration disabled (--no-config); no servers loaded.\n");
    }

    let (config, mcp_path) = match load_config_and_path(config_flag) {
        Ok(pair) => pair,
        Err(error) => return failure(error.message()),
    };
    let selected_ids = match config.selected_mcp_ids(None) {
        Ok(ids) => ids,
        Err(error) => return failure(error),
    };
    let entries = match list_configured_mcp_servers(&mcp_path, &selected_ids) {
        Ok(entries) => entries,
        Err(error) => return failure(error),
    };

    if json_output {
        let items: Vec<serde_json::Value> = entries.iter().map(entry_to_redacted_json).collect();
        return output(&format!(
            "{}\n",
            json!({
                "config_path": mcp_path,
                "disabled": false,
                "servers": items,
            })
        ));
    }

    if entries.is_empty() {
        return output(&format!(
            "No MCP servers configured ({}).\n",
            escape_untrusted_text(&mcp_path.display().to_string())
        ));
    }

    let mut text = format!(
        "Configured MCP servers ({}):\n",
        escape_untrusted_text(&mcp_path.display().to_string())
    );
    for entry in &entries {
        let cfg = &entry.config;
        let transport = if cfg.command.is_some() {
            "stdio"
        } else {
            "http"
        };
        let target = cfg.command.as_deref().or(cfg.url.as_deref()).unwrap_or("");
        let profile_badge = if entry.selected_by_profile {
            "selected"
        } else {
            "unselected"
        };
        let defer_suffix = match cfg.defer {
            Some(true) => "  defer=true",
            Some(false) => "  defer=false",
            None => "",
        };
        text.push_str(&format!(
            "  {}  {}  [{}]  {}  approval={}{defer_suffix}\n",
            escape_untrusted_text(&cfg.id),
            transport,
            profile_badge,
            escape_untrusted_text(target),
            approval_str(cfg.approval),
        ));
    }
    output(&text)
}

fn entry_to_redacted_json(entry: &ConfiguredMcpServerEntry) -> serde_json::Value {
    let cfg = &entry.config;
    let transport = if cfg.command.is_some() {
        McpTransport::Stdio
    } else {
        McpTransport::Http
    };
    let env_keys: Vec<&String> = cfg.env.keys().collect();
    let header_keys: Vec<&String> = cfg.headers.keys().collect();
    json!({
        "id": cfg.id,
        "transport": transport.as_str(),
        "selected_by_profile": entry.selected_by_profile,
        "command": cfg.command,
        "args": cfg.args,
        "url": cfg.url,
        "env_keys": env_keys,
        "header_keys": header_keys,
        "approval": approval_str(cfg.approval),
        "startup_timeout_sec": cfg.startup_timeout_sec,
        "tool_timeout_sec": cfg.tool_timeout_sec,
        "enabled_tools": cfg.enabled_tools,
        "disabled_tools": cfg.disabled_tools,
        "required": cfg.required,
        "defer": cfg.defer,
    })
}

fn run_add(server: McpServerConfig, config_flag: Option<&OsString>, json_output: bool) -> ExitCode {
    let (_config, mcp_path) = match load_config_and_path(config_flag) {
        Ok(pair) => pair,
        Err(error) => return failure(error.message()),
    };
    let transport = if server.command.is_some() {
        McpTransport::Stdio
    } else {
        McpTransport::Http
    };
    let id = server.id.clone();
    if let Err(error) = upsert_mcp_server(&mcp_path, &server) {
        return failure(error);
    }
    if json_output {
        output(&format!(
            "{}\n",
            json!({
                "status": "saved",
                "id": id,
                "transport": transport.as_str(),
                "config_path": mcp_path,
            })
        ))
    } else {
        output(&format!(
            "Saved MCP server '{}' ({}) to {}\n",
            escape_untrusted_text(&id),
            transport.as_str(),
            escape_untrusted_text(&mcp_path.display().to_string())
        ))
    }
}

fn run_remove(id: &str, config_flag: Option<&OsString>, json_output: bool) -> ExitCode {
    let (_config, mcp_path) = match load_config_and_path(config_flag) {
        Ok(pair) => pair,
        Err(error) => return failure(error.message()),
    };
    let removed = match remove_mcp_server(&mcp_path, id) {
        Ok(removed) => removed,
        Err(error) => return failure(error),
    };
    if json_output {
        output(&format!(
            "{}\n",
            json!({
                "status": if removed { "removed" } else { "not_found" },
                "id": id,
                "removed": removed,
                "config_path": mcp_path,
            })
        ))
    } else if removed {
        output(&format!(
            "Removed MCP server '{}' from {}\n",
            escape_untrusted_text(id),
            escape_untrusted_text(&mcp_path.display().to_string())
        ))
    } else {
        output(&format!(
            "MCP server '{}' not found in {}\n",
            escape_untrusted_text(id),
            escape_untrusted_text(&mcp_path.display().to_string())
        ))
    }
}

fn run_test(
    id: &str,
    workspace: Option<&std::path::Path>,
    config_flag: Option<&OsString>,
    json_output: bool,
) -> ExitCode {
    let (_config, mcp_path) = match load_config_and_path(config_flag) {
        Ok(pair) => pair,
        Err(error) => return failure(error.message()),
    };
    let entries = match list_configured_mcp_servers(&mcp_path, &[]) {
        Ok(entries) => entries,
        Err(error) => return failure(error),
    };
    let Some(entry) = entries.into_iter().find(|entry| entry.config.id == id) else {
        let msg = format!(
            "MCP server '{}' not found in {}",
            escape_untrusted_text(id),
            escape_untrusted_text(&mcp_path.display().to_string())
        );
        if json_output {
            let _ = output(&format!(
                "{}\n",
                json!({
                    "id": id,
                    "ready": false,
                    "reason": msg,
                })
            ));
            return ExitCode::FAILURE;
        }
        return failure(msg);
    };

    let transport = if entry.config.command.is_some() {
        McpTransport::Stdio
    } else {
        McpTransport::Http
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return failure(error),
    };

    let result = runtime.block_on(test_mcp_server_connection(&entry.config, workspace));
    match result {
        Ok(status) => {
            if json_output {
                let _ = output(&format!("{}\n", status_to_json(&status)));
            } else {
                print_status_text(&status);
            }
            if status.ready {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(reason) => {
            if json_output {
                let _ = output(&format!(
                    "{}\n",
                    json!({
                        "id": id,
                        "transport": transport.as_str(),
                        "enabled": true,
                        "ready": false,
                        "reason": reason,
                        "ready_tools": [],
                        "skipped_tools": [],
                    })
                ));
            } else {
                let _ = writeln!(
                    io::stderr().lock(),
                    "TARS: MCP server '{}' ({}) failed: {}",
                    escape_untrusted_text(id),
                    transport.as_str(),
                    escape_untrusted_text(&reason)
                );
            }
            ExitCode::FAILURE
        }
    }
}

fn status_to_json(status: &McpServerStatus) -> serde_json::Value {
    let ready_tools: Vec<serde_json::Value> = status
        .ready_tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "approval": approval_str(t.approval),
            })
        })
        .collect();
    let skipped_tools: Vec<serde_json::Value> = status
        .skipped_tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "reason": t.reason,
            })
        })
        .collect();
    json!({
        "id": status.id,
        "transport": status.transport.as_str(),
        "enabled": status.enabled,
        "ready": status.ready,
        "reason": status.reason,
        "ready_tools": ready_tools,
        "skipped_tools": skipped_tools,
    })
}

fn print_status_text(status: &McpServerStatus) {
    let mut text = format!(
        "MCP server '{}' ({}): {}\n",
        escape_untrusted_text(&status.id),
        status.transport.as_str(),
        if status.ready { "ready" } else { "failed" }
    );
    if let Some(reason) = &status.reason {
        text.push_str(&format!("Reason: {}\n", escape_untrusted_text(reason)));
    }
    text.push_str(&format!("Ready tools ({}):\n", status.ready_tools.len()));
    for tool in &status.ready_tools {
        let desc = if tool.description.is_empty() {
            String::new()
        } else {
            format!(" — {}", escape_untrusted_text(&tool.description))
        };
        text.push_str(&format!(
            "  {} [{}]{desc}\n",
            escape_untrusted_text(&tool.name),
            approval_str(tool.approval)
        ));
    }
    if !status.skipped_tools.is_empty() {
        text.push_str(&format!(
            "Skipped tools ({}):\n",
            status.skipped_tools.len()
        ));
        for tool in &status.skipped_tools {
            text.push_str(&format!(
                "  {} ({})\n",
                escape_untrusted_text(&tool.name),
                escape_untrusted_text(&tool.reason)
            ));
        }
    }
    let _ = output(&text);
}
