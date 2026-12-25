use super::io::output;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

const HELP: &str = "TARS — agent application

Usage: tars [interactive options]
       tars -p [prompt] [options]
       tars run --provider <protocol> --model <id> (--input <text> | --stdin | --image <path>) [options]
       tars session <create | run | list | show | compact | history | repair | rename | delete | fork | rewind | export-materials | export-markdown | import-legacy> [options]
       tars auth <set | list | remove | path> [options]
       tars mcp <list | add | remove | test> [options]
       tars trust <list | revoke> [options]
       tars tools <status | install> [options]
       tars acp [options]
       tars doctor [options]
       tars completions <bash | zsh | fish>
       tars update [--yes]

Interactive mode (default when stdin and stdout are terminals):
  --config FILE       Shared TOML configuration file
  --no-config         Ignore global configuration; conflicts with --config (requires --store)
  --profile NAME      Named model preset (otherwise default_profile)
  --store DIR         Session store directory (defaults to ~/.tars/data or $TARS_HOME/data)
  --recovery-dir DIR  Recovery export directory (default configured or current directory)
  --workspace DIR     Workspace root directory for the session
  -c, --continue      Continue the most recently updated saved session
  -r, --resume [SEL]  Resume a saved session by ID/prefix, or open session picker
  --code-execution    Enable sandboxed read-only run_code
  --no-code-execution Disable run_code even when enabled in configuration

Interactive slash commands:
  /doctor    Check configuration, credentials, storage, sandbox and tools
  /trust     Show folder trust and workspace .tars trust status
  /init      Analyze the workspace and create or update AGENTS.md
  /new       Create a session with model settings (F2)
  /clear     Start a fresh session with the current model preset and workspace
  /resume    Open the session picker or jump to a session by ID/prefix
  /model     Switch model or profile in the current session
  /sessions  Find and open a saved or active session
  /agents    List session agents and switch transcript view
  /mode      Show or change the permission mode (Shift-Tab cycles)
  /copy      Copy last reply, fenced code block, or session ID
  /compact   Summarize and replace the current context
  /help      Keyboard shortcuts and session behavior

Commands:
  -p, --print    Run headlessly with positional prompt or piped stdin; see tars -p --help
  run            Execute one work with a real model and explicitly selected workspace tools; see tars run --help
  session        Save and reopen sessions; see tars session --help
  auth           Manage isolated 0600 model credentials (credentials.toml); see tars auth --help
  mcp            Manage and test MCP servers in mcp.json; see tars mcp --help
  trust          List or revoke trusted workspace folders; see tars trust --help
  tools          Check or install the external search tool; see tars tools --help
  acp            Serve an editor over ACP v1 stdio (preview); see tars acp --help
  doctor         Run read-only environment and configuration diagnostics; see tars doctor --help
  completions    Generate static shell completion scripts; see tars completions --help
  update         Download and install the latest verified tars release; see tars update --help

Run options:
  --provider     openai-chat | openai-responses | anthropic (or configured profile)
  --model        Model identifier (or configured profile)
  --input        User text; mutually exclusive with --stdin
  --stdin        Read UTF-8 user text until EOF
  --image        Attach a local PNG/JPEG/GIF/WebP image file (repeatable, max 8;
                 text may be omitted when at least one --image is provided)
  --credential   Credential store entry name in credentials.toml (conflicts with --api-key-env)
  --api-key-env  Explicit credential environment variable (overrides credentials.toml; conflicts with --credential)
  --endpoint     Full HTTP endpoint override, including the path
  --timeout-secs Work deadline, 1–86400 seconds (default 600)
  --max-output-tokens  Output token limit per model call (no default; required by anthropic; alias --max-tokens)
  --reasoning-effort, --effort
                 Thinking effort (`off`, `low`, `medium`, `high`, `xhigh`, `max`, `default`)
  --extra-body   JSON object of further request fields, sent as written
  --extra-tools  JSON array of provider-native tool objects, sent as written
  --web-search   Enable native or client web search (conflicts with --no-web-search)
  --no-web-search  Disable web search even when enabled in configuration
  --render-options  JSON object of the protocol's render options, e.g. max_tokens_field
  --max-model-attempts  Model calls per round on transient or rate-limit failure (default 1)
  --context-window   Model context window in tokens; omitted leaves it unknown and
                 disables automatic compaction
  --auto-compact on | off | PERCENT: automatic compaction switch, or a trigger
                 percentage in 10–95 that also enables it (default on, 70)
  --prompt-cache on | off: prompt caching switch (default on)
  --tool-search  auto | always | off: deferred MCP tool search mode (default auto)
  --code-execution     Enable sandboxed read-only run_code (conflicts with --no-code-execution)
  --no-code-execution  Disable run_code even when enabled in configuration
  --workspace    Root directory for workspace tools; relative to current directory
  --tools        Comma-separated list_directory,read_file,search_text,find_files,write_file,edit_file,run_command (default empty)
  --command-network  Command network: none or open (default none)
  --mcp          Comma-separated ids from mcp.json (default: profile; empty disables)
  --permission-mode  read-only | ask | workspace-access | full-access (default: profile or ask)
                 Initial permission mode for transient work. In ask mode, asks for
                 confirmation when stdin and stderr are interactive terminals and input is
                 not from --stdin; otherwise rejects without blocking.
  --system       Inline static custom system prompt (conflicts with --system-file)
  --system-file  UTF-8 static custom system prompt file, relative to cwd
  --dynamic-context       Inline dynamic custom context (conflicts with --dynamic-context-file)
  --dynamic-context-file  UTF-8 dynamic custom context file, relative to cwd
  --skill-dir    Additional skill directory, relative to cwd (repeatable; ordered after
                 configured dirs and before <workspace>/.tars/skills)
  --no-skills    Disable skills discovery, <available_skills> injection, and load_skill
                 (conflicts with --skill-dir)
  --no-agents    Disable agent discovery, <available_agents> injection, and collaboration tools
  --load         Import a Context material file into a new session
  --save         Replace a material file after completion or controlled interruption
  --json         Output a structured result instead of answer text
  --stream       Stream incremental response text to stdout and status to stderr
  --stream-json  Stream NDJSON progress events and terminal result to stdout
  --output-format  text | json | stream-json (conflicts with --json/--stream/--stream-json)
  --config       Shared TOML configuration file
  --profile      Named model preset (otherwise default_profile)
  --no-config    Ignore global configuration; conflicts with --config

Options:
  -h, --help     Show this help
  -V, --version  Show the version

Run/session/tools/auth read --config, then TARS_CONFIG, then the global config path.
Explicit options override configured fields. Saved sessions keep their definition.
Material export and --load import contain only the current Context, never the
replaced blocks kept in history records.
Exit codes: 0 complete, 1 execution/configuration/file error, 2 arguments,
124 deadline, 130 cancelled. Ctrl-C cancels work and waits for returned materials.
";

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.collect();
    match args.as_slice() {
        [] => {
            if io::stdin().is_terminal() && io::stdout().is_terminal() {
                tars_tui::run(std::iter::empty::<OsString>())
            } else {
                output(HELP)
            }
        }
        [one] if one == "-h" || one == "--help" => output(HELP),
        [one] if one == "-V" || one == "--version" => {
            output(&format!("tars {}\n", env!("CARGO_PKG_VERSION")))
        }
        [one, rest @ ..] if one == "acp" => super::acp::run(rest),
        [one] if one == "run" => output(super::options::HELP),
        [one, help] if one == "run" && (help == "--help" || help == "-h") => {
            output(super::options::HELP)
        }
        [one, rest @ ..] if one == "run" => match super::options::RunOptions::parse(rest) {
            Ok(options) => super::execute::run(options),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars run --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        [one] if one == "session" => output(super::session::HELP),
        [one, help] if one == "session" && (help == "--help" || help == "-h") => {
            output(super::session::HELP)
        }
        [one, command, help]
            if one == "session"
                && is_session_subcommand(command.to_str())
                && (help == "--help" || help == "-h") =>
        {
            output(super::session::subcommand_help(
                command.to_str().unwrap_or(""),
            ))
        }
        [one, command, _, help]
            if one == "session"
                && is_session_subcommand(command.to_str())
                && (help == "--help" || help == "-h") =>
        {
            output(super::session::subcommand_help(
                command.to_str().unwrap_or(""),
            ))
        }
        [one, rest @ ..] if one == "session" => match super::session::SessionCommand::parse(rest) {
            Ok(command) => super::session::run(command),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars session --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        [one] if one == "auth" => output(super::auth::HELP),
        [one, help] if one == "auth" && (help == "--help" || help == "-h") => {
            output(super::auth::HELP)
        }
        [one, command, rest @ ..]
            if one == "auth"
                && matches!(command.to_str(), Some("set" | "list" | "remove" | "path"))
                && rest.iter().any(|arg| arg == "--help" || arg == "-h") =>
        {
            output(super::auth::subcommand_help(command.to_str().unwrap_or("")))
        }
        [one, rest @ ..] if one == "auth" => match super::auth::AuthCommand::parse(rest) {
            Ok(command) => super::auth::run(command),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars auth --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        [one] if one == "mcp" => output(super::mcp::HELP),
        [one, help] if one == "mcp" && (help == "--help" || help == "-h") => {
            output(super::mcp::HELP)
        }
        [one, rest @ ..] if one == "mcp" => match super::mcp::McpCommand::parse(rest) {
            Ok(command) => super::mcp::run(command),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars mcp --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        [one] if one == "trust" => output(super::trust::HELP),
        [one, help] if one == "trust" && (help == "--help" || help == "-h") => {
            output(super::trust::HELP)
        }
        [one, command, rest @ ..]
            if one == "trust"
                && matches!(command.to_str(), Some("list" | "revoke"))
                && rest.iter().any(|arg| arg == "--help" || arg == "-h") =>
        {
            output(super::trust::subcommand_help(
                command.to_str().unwrap_or(""),
            ))
        }
        [one, rest @ ..] if one == "trust" => match super::trust::TrustCommand::parse(rest) {
            Ok(command) => super::trust::run(command),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars trust --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        [one] if one == "tools" => output(super::tools::HELP),
        [one, help] if one == "tools" && (help == "--help" || help == "-h") => {
            output(super::tools::HELP)
        }
        [one, command, help]
            if one == "tools"
                && matches!(command.to_str(), Some("status" | "install"))
                && (help == "--help" || help == "-h") =>
        {
            output(super::tools::subcommand_help(
                command.to_str().unwrap_or(""),
            ))
        }
        [one, rest @ ..] if one == "tools" => match super::tools::ToolsCommand::parse(rest) {
            Ok(command) => super::tools::run(command),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars tools --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        [one, help] if one == "doctor" && (help == "--help" || help == "-h") => {
            output(super::doctor::HELP)
        }
        [one, rest @ ..] if one == "doctor" => match super::doctor::DoctorOptions::parse(rest) {
            Ok(options) => super::doctor::run(options),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars doctor --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        [one, help] if one == "completions" && (help == "--help" || help == "-h") => {
            output(super::completions::HELP)
        }
        [one, rest @ ..] if one == "completions" => {
            match super::completions::CompletionsCommand::parse(rest) {
                Ok(command) => super::completions::run(command),
                Err(error) => {
                    let hint = if error.is_argument() {
                        ". Use tars completions --help."
                    } else {
                        ""
                    };
                    let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                    error.exit_code()
                }
            }
        }
        [one, help] if one == "update" && (help == "--help" || help == "-h") => {
            output(super::update::HELP)
        }
        [one, rest @ ..] if one == "update" => match super::update::UpdateCommand::parse(rest) {
            Ok(command) => super::update::run(command),
            Err(error) => {
                let hint = if error.is_argument() {
                    ". Use tars update --help."
                } else {
                    ""
                };
                let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                error.exit_code()
            }
        },
        _ if super::print::is_print_invocation(&args) => {
            match super::print::PrintCommand::parse(&args) {
                Ok(command) => super::print::run(command),
                Err(error) => {
                    let hint = if error.is_argument() {
                        ". Use tars -p --help."
                    } else {
                        ""
                    };
                    let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
                    error.exit_code()
                }
            }
        }
        _ if is_interactive_invocation(&args) => tars_tui::run(args),
        _ => {
            let _ = writeln!(
                io::stderr().lock(),
                "Unsupported arguments. Use tars --help."
            );
            ExitCode::from(2)
        }
    }
}

/// Returns whether top-level `args` form an interactive TUI invocation.
///
/// Scans tokens before `--`, skipping values consumed by value-taking flags
/// (including an optional selector after `-r` / `--resume` when the next token
/// does not start with `-`). Standalone `-h`/`--help` and `-V`/`--version` are
/// handled earlier; here they are permitted only alongside interactive flags.
fn is_interactive_invocation(args: &[OsString]) -> bool {
    let mut saw_interactive_flag = false;
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        let Some(token) = arg.to_str() else {
            return false;
        };
        if token == "--" {
            break;
        }
        match token {
            "--config" | "--profile" | "--store" | "--recovery-dir" | "--workspace" => {
                saw_interactive_flag = true;
                if iter
                    .peek()
                    .and_then(|next| next.to_str())
                    .is_some_and(|next| !next.starts_with("--"))
                {
                    let _ = iter.next();
                }
            }
            "-r" | "--resume" => {
                saw_interactive_flag = true;
                if iter
                    .peek()
                    .and_then(|next| next.to_str())
                    .is_some_and(|next| !next.starts_with('-'))
                {
                    let _ = iter.next();
                }
            }
            "--no-config"
            | "--code-execution"
            | "--no-code-execution"
            | "--web-search"
            | "--no-web-search"
            | "-c"
            | "--continue" => {
                saw_interactive_flag = true;
            }
            "-h" | "--help" | "-V" | "--version" => {}
            _ => return false,
        }
    }
    saw_interactive_flag
}

fn is_session_subcommand(command: Option<&str>) -> bool {
    matches!(
        command,
        Some(
            "create"
                | "run"
                | "list"
                | "show"
                | "compact"
                | "history"
                | "repair"
                | "rename"
                | "delete"
                | "fork"
                | "rewind"
                | "export-materials"
                | "export-markdown"
                | "import-legacy"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::{HELP, is_interactive_invocation};
    use std::ffi::OsString;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn top_level_help_documents_current_commands_flags_and_omits_legacy_terms() {
        for expected in [
            "Usage: tars [interactive options]",
            "--no-config",
            "--code-execution",
            "-c, --continue",
            "-r, --resume",
            "--workspace",
            "/doctor",
            "/trust",
            "/init",
            "/new",
            "/clear",
            "/resume",
            "/model",
            "/sessions",
            "/agents",
            "/mode",
            "/compact",
            "/help",
            "tars run --provider <protocol>",
            "tars session <create | run | list | show | compact | history | repair | rename | delete | fork | rewind | export-materials | export-markdown | import-legacy>",
            "tars trust <list | revoke>",
            "tars tools <status | install>",
            "tars doctor",
            "tars completions <bash | zsh | fish>",
            "tars update [--yes]",
            "Download and install the latest verified tars release",
        ] {
            assert!(HELP.contains(expected), "missing '{expected}' in HELP");
        }
        for legacy in [
            "tars demo",
            "offline single-session",
            "tars-tui",
            "prototype",
        ] {
            assert!(
                !HELP.contains(legacy),
                "unexpected legacy '{legacy}' in HELP"
            );
        }
    }

    #[test]
    fn interactive_invocation_routing_detects_interactive_flags_and_rejects_unknown_args() {
        for valid in [
            &["-c"][..],
            &["--continue"],
            &["-r"],
            &["--resume", "abc"],
            &["-r", "--profile", "fast"],
            &["--store", "/tmp/s", "-c", "-h"],
            &["--workspace", "/tmp/ws"],
            &["-r", "prefix", "-V"],
            &["--no-config"],
            &["--code-execution"],
        ] {
            assert!(
                is_interactive_invocation(&os(valid)),
                "expected interactive: {valid:?}"
            );
        }
        for invalid in [
            &[][..],
            &["--", "-c"],
            &["foo", "--help"],
            &["unknown"],
            &["run"],
        ] {
            assert!(
                !is_interactive_invocation(&os(invalid)),
                "expected non-interactive: {invalid:?}"
            );
        }
    }
}
