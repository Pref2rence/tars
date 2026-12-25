use super::super::configuration::CliError;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use tars_governance::escape_untrusted_text;
use tars_kernel::definition::{McpApproval, McpServerConfig};

pub(in crate::cli) const HELP: &str = "Manage and test MCP servers in mcp.json

Usage: tars mcp list [--config <file> | --no-config] [--json]
       tars mcp add <id> (--command <cmd> [--arg <arg>]... [--env KEY=${VAR}]... | --url <http-url> [--header KEY=VAL]...) [options]
       tars mcp remove <id> [--config <file>] [--json]
       tars mcp test <id> [--workspace <dir>] [--config <file>] [--json]

Commands:
  list           List configured MCP servers from mcp.json (redacted)
  add            Add or update an MCP server in mcp.json (secrets must use ${VAR})
  remove         Remove an MCP server from mcp.json
  test           Probe one MCP server with an isolated one-shot connection

Options:
  --config FILE  Shared TOML configuration file (resolves sibling mcp.json)
  --no-config    Disable global configuration (only supported on list)
  --json         Output structured JSON
  -h, --help     Show this help
";

const LIST_HELP: &str = "List configured MCP servers from mcp.json

Usage: tars mcp list [--config <file> | --no-config] [--json]

Options:
  --config FILE  Shared TOML configuration file
  --no-config    Ignore global configuration; report empty/disabled
  --json         Output structured JSON
  -h, --help     Show this help
";

const ADD_HELP: &str = "Add or update one MCP server in mcp.json

Usage: tars mcp add <id> --command <cmd> [--arg <arg>]... [--env KEY=${VAR}]... [options]
       tars mcp add <id> --url <http-url> [--header KEY=VAL]... [options]

Arguments:
  <id>                     Server ID (1..=16 lowercase ASCII letters, digits, or '-')

Transport options (choose --command or --url):
  --command CMD            Executable for a local stdio server
  --arg ARG                Command argument (repeatable)
  --env KEY=VAL            Environment variable (repeatable; secrets must use ${VAR})
  --url HTTP_URL           Endpoint URL for a remote HTTP server
  --header KEY=VAL         HTTP header (repeatable; secrets must use ${VAR})

Behavior options:
  --approval MODE          prompt | writes | approve (default: prompt)
  --enabled-tool NAME      Allow only listed server tool(s) (repeatable; conflicts with --disabled-tool)
  --disabled-tool NAME     Exclude listed server tool(s) (repeatable; conflicts with --enabled-tool)
  --startup-timeout SECS   Startup deadline 1..=60 seconds (default: 10)
  --tool-timeout SECS      Per-call deadline 1..=3600 seconds (default: 60)
  --required               Fail session opening if this server fails to start
  --config FILE            Shared TOML configuration file
  --json                   Output structured JSON
  -h, --help               Show this help
";

const REMOVE_HELP: &str = "Remove one MCP server from mcp.json

Usage: tars mcp remove <id> [--config <file>] [--json]

Arguments:
  <id>           Server ID to remove

Options:
  --config FILE  Shared TOML configuration file
  --json         Output structured JSON
  -h, --help     Show this help
";

const TEST_HELP: &str = "Probe one configured MCP server with a one-shot connection

Usage: tars mcp test <id> [--workspace <dir>] [--config <file>] [--json]

Arguments:
  <id>              Server ID configured in mcp.json

Options:
  --workspace DIR   Optional workspace root directory for relative command/CWD resolution
  --config FILE     Shared TOML configuration file
  --json            Output structured JSON
  -h, --help        Show this help
";

pub(in crate::cli) enum McpCommand {
    Help(&'static str),
    List {
        config: Option<OsString>,
        no_config: bool,
        json: bool,
    },
    Add {
        server: Box<McpServerConfig>,
        config: Option<OsString>,
        json: bool,
    },
    Remove {
        id: String,
        config: Option<OsString>,
        json: bool,
    },
    Test {
        id: String,
        workspace: Option<PathBuf>,
        config: Option<OsString>,
        json: bool,
    },
}

impl McpCommand {
    pub(in crate::cli) fn parse(args: &[OsString]) -> Result<Self, CliError> {
        let (subcommand, rest) = args.split_first().ok_or("mcp command is required")?;
        let subcommand = subcommand.to_str().ok_or("mcp command must be UTF-8")?;
        match subcommand {
            "-h" | "--help" => Ok(Self::Help(HELP)),
            "list" => parse_list(rest),
            "add" => parse_add(rest),
            "remove" => parse_remove(rest),
            "test" => parse_test(rest),
            other => Err(CliError::argument(format!(
                "unknown mcp command: {}; use tars mcp --help",
                escape_untrusted_text(other)
            ))),
        }
    }
}

fn has_help_flag_skipping_values(args: &[OsString], value_flags: &[&str]) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(token) = arg.to_str() else {
            continue;
        };
        if token == "--" {
            return false;
        }
        if matches!(token, "-h" | "--help") {
            return true;
        }
        if value_flags.contains(&token) {
            let _ = iter.next();
        }
    }
    false
}

fn parse_list(args: &[OsString]) -> Result<McpCommand, CliError> {
    if has_help_flag_skipping_values(args, &["--config"]) {
        return Ok(McpCommand::Help(LIST_HELP));
    }
    let mut config: Option<OsString> = None;
    let mut no_config = false;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let token = arg.to_str().ok_or("argument must be UTF-8")?;
        match token {
            "--json" => {
                if json {
                    return Err(CliError::argument("duplicate option: --json"));
                }
                json = true;
            }
            "--no-config" => {
                if no_config {
                    return Err(CliError::argument("duplicate option: --no-config"));
                }
                no_config = true;
            }
            "--config" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --config requires a value"))?;
                if config.is_some() {
                    return Err(CliError::argument("duplicate option: --config"));
                }
                if value.is_empty() {
                    return Err(CliError::argument("option --config must not be empty"));
                }
                config = Some(value.clone());
            }
            other if !other.starts_with('-') => {
                return Err(CliError::argument(format!(
                    "unexpected positional argument: {}",
                    escape_untrusted_text(other)
                )));
            }
            other => {
                return Err(CliError::argument(format!(
                    "unknown option: {}",
                    escape_untrusted_text(other)
                )));
            }
        }
    }
    if config.is_some() && no_config {
        return Err(CliError::argument(
            "--config and --no-config are mutually exclusive",
        ));
    }
    Ok(McpCommand::List {
        config,
        no_config,
        json,
    })
}

fn parse_add(args: &[OsString]) -> Result<McpCommand, CliError> {
    if has_help_flag_skipping_values(
        args,
        &[
            "--command",
            "--arg",
            "--env",
            "--url",
            "--header",
            "--approval",
            "--enabled-tool",
            "--disabled-tool",
            "--startup-timeout",
            "--tool-timeout",
            "--config",
        ],
    ) {
        return Ok(McpCommand::Help(ADD_HELP));
    }

    let mut id: Option<String> = None;
    let mut command: Option<String> = None;
    let mut args_list: Vec<String> = Vec::new();
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut url: Option<String> = None;
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut approval: Option<McpApproval> = None;
    let mut enabled_tools: Vec<String> = Vec::new();
    let mut disabled_tools: Vec<String> = Vec::new();
    let mut startup_timeout_sec: Option<u64> = None;
    let mut tool_timeout_sec: Option<u64> = None;
    let mut required = false;
    let mut config: Option<OsString> = None;
    let mut json = false;

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let token = arg.to_str().ok_or("argument must be UTF-8")?;
        match token {
            "--no-config" => {
                return Err(CliError::argument(
                    "--no-config cannot be used with tars mcp add",
                ));
            }
            "--json" => {
                if json {
                    return Err(CliError::argument("duplicate option: --json"));
                }
                json = true;
            }
            "--required" => {
                if required {
                    return Err(CliError::argument("duplicate option: --required"));
                }
                required = true;
            }
            "--config" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --config requires a value"))?;
                if config.is_some() {
                    return Err(CliError::argument("duplicate option: --config"));
                }
                if value.is_empty() {
                    return Err(CliError::argument("option --config must not be empty"));
                }
                config = Some(value.clone());
            }
            "--command" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --command requires a value"))?
                    .to_str()
                    .ok_or("option --command must be UTF-8")?;
                if command.is_some() {
                    return Err(CliError::argument("duplicate option: --command"));
                }
                if value.is_empty() {
                    return Err(CliError::argument("option --command must not be empty"));
                }
                command = Some(value.to_owned());
            }
            "--arg" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --arg requires a value"))?
                    .to_str()
                    .ok_or("option --arg must be UTF-8")?;
                args_list.push(value.to_owned());
            }
            "--env" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --env requires a value"))?
                    .to_str()
                    .ok_or("option --env must be UTF-8")?;
                let Some((k, v)) = value.split_once('=') else {
                    return Err(CliError::argument("option --env must be KEY=VALUE"));
                };
                if k.trim().is_empty() {
                    return Err(CliError::argument("option --env key must not be empty"));
                }
                env.insert(k.trim().to_owned(), v.to_owned());
            }
            "--url" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --url requires a value"))?
                    .to_str()
                    .ok_or("option --url must be UTF-8")?;
                if url.is_some() {
                    return Err(CliError::argument("duplicate option: --url"));
                }
                if value.is_empty() {
                    return Err(CliError::argument("option --url must not be empty"));
                }
                url = Some(value.to_owned());
            }
            "--header" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --header requires a value"))?
                    .to_str()
                    .ok_or("option --header must be UTF-8")?;
                let Some((k, v)) = value.split_once('=') else {
                    return Err(CliError::argument("option --header must be KEY=VALUE"));
                };
                if k.trim().is_empty() {
                    return Err(CliError::argument("option --header key must not be empty"));
                }
                headers.insert(k.trim().to_owned(), v.to_owned());
            }
            "--approval" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --approval requires a value"))?
                    .to_str()
                    .ok_or("option --approval must be UTF-8")?;
                if approval.is_some() {
                    return Err(CliError::argument("duplicate option: --approval"));
                }
                approval = Some(match value {
                    "prompt" => McpApproval::Prompt,
                    "writes" => McpApproval::Writes,
                    "approve" => McpApproval::Approve,
                    _ => {
                        return Err(CliError::argument(
                            "--approval must be prompt, writes, or approve",
                        ));
                    }
                });
            }
            "--enabled-tool" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --enabled-tool requires a value"))?
                    .to_str()
                    .ok_or("option --enabled-tool must be UTF-8")?;
                if value.is_empty() {
                    return Err(CliError::argument(
                        "option --enabled-tool must not be empty",
                    ));
                }
                enabled_tools.push(value.to_owned());
            }
            "--disabled-tool" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --disabled-tool requires a value"))?
                    .to_str()
                    .ok_or("option --disabled-tool must be UTF-8")?;
                if value.is_empty() {
                    return Err(CliError::argument(
                        "option --disabled-tool must not be empty",
                    ));
                }
                disabled_tools.push(value.to_owned());
            }
            "--startup-timeout" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --startup-timeout requires a value"))?
                    .to_str()
                    .ok_or("option --startup-timeout must be UTF-8")?;
                if startup_timeout_sec.is_some() {
                    return Err(CliError::argument("duplicate option: --startup-timeout"));
                }
                let secs = value
                    .parse::<u64>()
                    .ok()
                    .filter(|v| (1..=60).contains(v))
                    .ok_or_else(|| {
                        CliError::argument("--startup-timeout must be an integer in 1..=60")
                    })?;
                startup_timeout_sec = Some(secs);
            }
            "--tool-timeout" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --tool-timeout requires a value"))?
                    .to_str()
                    .ok_or("option --tool-timeout must be UTF-8")?;
                if tool_timeout_sec.is_some() {
                    return Err(CliError::argument("duplicate option: --tool-timeout"));
                }
                let secs = value
                    .parse::<u64>()
                    .ok()
                    .filter(|v| (1..=3600).contains(v))
                    .ok_or_else(|| {
                        CliError::argument("--tool-timeout must be an integer in 1..=3600")
                    })?;
                tool_timeout_sec = Some(secs);
            }
            other if !other.starts_with('-') => {
                if id.is_some() {
                    return Err(CliError::argument(format!(
                        "unexpected positional argument: {}",
                        escape_untrusted_text(other)
                    )));
                }
                id = Some(other.to_owned());
            }
            other => {
                return Err(CliError::argument(format!(
                    "unknown option: {}",
                    escape_untrusted_text(other)
                )));
            }
        }
    }

    let id = id.ok_or("MCP server id is required")?;
    if !valid_server_id(&id) {
        return Err(CliError::argument(
            "MCP server id must be 1..=16 lowercase ASCII letters, digits, or '-'",
        ));
    }

    match (&command, &url) {
        (Some(_), Some(_)) => {
            return Err(CliError::argument(
                "--command and --url are mutually exclusive",
            ));
        }
        (None, None) => {
            return Err(CliError::argument("one of --command or --url is required"));
        }
        (Some(_), None) if !headers.is_empty() => {
            return Err(CliError::argument("--header can only be used with --url"));
        }
        (None, Some(_)) if !args_list.is_empty() || !env.is_empty() => {
            return Err(CliError::argument(
                "--arg and --env can only be used with --command",
            ));
        }
        _ => {}
    }

    if !enabled_tools.is_empty() && !disabled_tools.is_empty() {
        return Err(CliError::argument(
            "--enabled-tool and --disabled-tool are mutually exclusive",
        ));
    }

    let server = McpServerConfig {
        id,
        command,
        args: args_list,
        url,
        env,
        headers,
        startup_timeout_sec: startup_timeout_sec.unwrap_or(10),
        tool_timeout_sec: tool_timeout_sec.unwrap_or(60),
        enabled_tools: (!enabled_tools.is_empty()).then_some(enabled_tools),
        disabled_tools: (!disabled_tools.is_empty()).then_some(disabled_tools),
        approval: approval.unwrap_or_default(),
        tools: BTreeMap::new(),
        required,
        defer: None,
    };

    Ok(McpCommand::Add {
        server: Box::new(server),
        config,
        json,
    })
}

fn parse_remove(args: &[OsString]) -> Result<McpCommand, CliError> {
    if has_help_flag_skipping_values(args, &["--config"]) {
        return Ok(McpCommand::Help(REMOVE_HELP));
    }
    let mut id: Option<String> = None;
    let mut config: Option<OsString> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let token = arg.to_str().ok_or("argument must be UTF-8")?;
        match token {
            "--no-config" => {
                return Err(CliError::argument(
                    "--no-config cannot be used with tars mcp remove",
                ));
            }
            "--json" => {
                if json {
                    return Err(CliError::argument("duplicate option: --json"));
                }
                json = true;
            }
            "--config" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --config requires a value"))?;
                if config.is_some() {
                    return Err(CliError::argument("duplicate option: --config"));
                }
                if value.is_empty() {
                    return Err(CliError::argument("option --config must not be empty"));
                }
                config = Some(value.clone());
            }
            other if !other.starts_with('-') => {
                if id.is_some() {
                    return Err(CliError::argument(format!(
                        "unexpected positional argument: {}",
                        escape_untrusted_text(other)
                    )));
                }
                id = Some(other.to_owned());
            }
            other => {
                return Err(CliError::argument(format!(
                    "unknown option: {}",
                    escape_untrusted_text(other)
                )));
            }
        }
    }
    let id = id.ok_or("MCP server id is required")?;
    if !valid_server_id(&id) {
        return Err(CliError::argument(
            "MCP server id must be 1..=16 lowercase ASCII letters, digits, or '-'",
        ));
    }
    Ok(McpCommand::Remove { id, config, json })
}

fn parse_test(args: &[OsString]) -> Result<McpCommand, CliError> {
    if has_help_flag_skipping_values(args, &["--config", "--workspace"]) {
        return Ok(McpCommand::Help(TEST_HELP));
    }
    let mut id: Option<String> = None;
    let mut workspace: Option<PathBuf> = None;
    let mut config: Option<OsString> = None;
    let mut json = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let token = arg.to_str().ok_or("argument must be UTF-8")?;
        match token {
            "--no-config" => {
                return Err(CliError::argument(
                    "--no-config cannot be used with tars mcp test",
                ));
            }
            "--json" => {
                if json {
                    return Err(CliError::argument("duplicate option: --json"));
                }
                json = true;
            }
            "--config" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --config requires a value"))?;
                if config.is_some() {
                    return Err(CliError::argument("duplicate option: --config"));
                }
                if value.is_empty() {
                    return Err(CliError::argument("option --config must not be empty"));
                }
                config = Some(value.clone());
            }
            "--workspace" => {
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::argument("option --workspace requires a value"))?;
                if workspace.is_some() {
                    return Err(CliError::argument("duplicate option: --workspace"));
                }
                if value.is_empty() {
                    return Err(CliError::argument("option --workspace must not be empty"));
                }
                workspace = Some(PathBuf::from(value));
            }
            other if !other.starts_with('-') => {
                if id.is_some() {
                    return Err(CliError::argument(format!(
                        "unexpected positional argument: {}",
                        escape_untrusted_text(other)
                    )));
                }
                id = Some(other.to_owned());
            }
            other => {
                return Err(CliError::argument(format!(
                    "unknown option: {}",
                    escape_untrusted_text(other)
                )));
            }
        }
    }
    let id = id.ok_or("MCP server id is required")?;
    if !valid_server_id(&id) {
        return Err(CliError::argument(
            "MCP server id must be 1..=16 lowercase ASCII letters, digits, or '-'",
        ));
    }
    Ok(McpCommand::Test {
        id,
        workspace,
        config,
        json,
    })
}

pub(super) fn valid_server_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 16
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
