use super::configuration::{self, CliError, PreludeCliOptions};
use super::output_format::{OutputFormat, OutputFormatBuilder};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use tars_governance::escape_untrusted_text;
use tars_kernel::definition::SessionDefinition;
use tars_tools::external_tools::ExternalTools;

pub(super) const HELP: &str = "Execute one transient work with a real model

Usage: tars run --provider <protocol> --model <id> (--input <text> | --stdin | --image <path>) [options]

Options:
  --provider          openai-chat | openai-responses | anthropic (or configured profile)
  --model             Model identifier (or configured profile)
  --input             User text; mutually exclusive with --stdin
  --stdin             Read UTF-8 user text until EOF
  --image             Attach a local PNG/JPEG/GIF/WebP image file (repeatable, max 8;
                      text may be omitted when at least one --image is provided)
  --credential        Credential entry name in credentials.toml (conflicts with --api-key-env)
  --api-key-env       Explicit credential environment variable (overrides credentials.toml; conflicts with --credential)
  --endpoint          Full HTTP endpoint override, including the path
  --timeout-secs      Work deadline, 1–86400 seconds (default 600)
  --max-output-tokens Output token limit per model call (no default; required by anthropic; alias --max-tokens)
  --reasoning-effort, --effort
                      Reasoning effort (off | low | medium | high | xhigh | max | default)
  --extra-body        JSON object of further request fields, sent as written
  --extra-tools       JSON array of provider-native tool objects, sent as written
  --web-search        Enable native or client web search (conflicts with --no-web-search)
  --no-web-search     Disable web search even when enabled in configuration
  --render-options    JSON object of the protocol's render options, e.g. max_tokens_field
  --max-model-attempts  Model calls per round on transient or rate-limit failure (default 1)
  --context-window    Model context window in tokens; omitted leaves it unknown and
                      disables automatic compaction
  --auto-compact      on | off | PERCENT: automatic compaction switch, or a trigger
                      percentage in 10–95 that also enables it (default on, 70)
  --prompt-cache      on | off: prompt caching switch (default on)
  --tool-search       auto | always | off: deferred MCP tool search mode (default auto)
  --code-execution    Enable sandboxed read-only run_code (conflicts with --no-code-execution)
  --no-code-execution Disable run_code even when enabled in configuration
  --workspace         Root directory for workspace tools; relative to current directory
  --tools             Comma-separated list_directory,read_file,search_text,find_files,write_file,edit_file,run_command (default empty)
  --command-network   Command network: none or open (default none)
  --mcp               Comma-separated ids from mcp.json (default: profile; empty disables)
  --permission-mode   read-only | ask | workspace-access | full-access (default: profile or ask)
  --system            Inline static custom system prompt (conflicts with --system-file)
  --system-file       UTF-8 static custom system prompt file, relative to cwd
  --dynamic-context       Inline dynamic custom context (conflicts with --dynamic-context-file)
  --dynamic-context-file  UTF-8 dynamic custom context file, relative to cwd
  --skill-dir         Additional skill directory, relative to cwd (repeatable)
  --no-skills         Disable skills discovery, <available_skills> injection, and load_skill
                      (conflicts with --skill-dir)
  --no-agents         Disable agent discovery, <available_agents> injection, and collaboration tools
  --load              Import a Context material file into a new session
  --save              Replace a material file after completion or controlled interruption
  --json              Output a structured JSON result object
  --stream            Stream incremental response text to stdout and status to stderr
  --stream-json       Stream NDJSON progress events and terminal result to stdout
  --output-format     text | json | stream-json (conflicts with --json/--stream/--stream-json)
  --config            Shared TOML configuration file
  --profile           Named model preset (otherwise default_profile)
  --no-config         Ignore global configuration; conflicts with --config
  -h, --help          Show this help
";

pub(super) struct RunOptions {
    pub definition: SessionDefinition,
    /// Resolved once from the loaded configuration and handed to the host.
    pub external_tools: ExternalTools,
    pub model_profiles: std::collections::BTreeMap<String, tars_catalog::agents::ModelProfile>,
    pub web_search: Option<tars_kernel::definition::WebSearchConfig>,
    pub session_id_header: Option<String>,
    pub coordinator: tars_kernel::definition::CoordinatorSettings,
    pub user_rules_path: Option<PathBuf>,
    pub credentials_path: Option<PathBuf>,
    pub input: Option<String>,
    pub stdin: bool,
    pub images: Vec<PathBuf>,
    pub load: Option<PathBuf>,
    pub save: Option<PathBuf>,
    pub output_format: OutputFormat,
}

impl RunOptions {
    pub fn parse(args: &[OsString]) -> Result<Self, CliError> {
        let mut values = HashMap::new();
        let mut seen_flags = HashMap::new();
        let mut skill_dirs = Vec::new();
        let mut images = Vec::new();
        let mut no_skills = false;
        let mut no_agents = false;
        let mut code_execution = false;
        let mut no_code_execution = false;
        let mut web_search = false;
        let mut no_web_search = false;
        let mut stdin = false;
        let mut format_builder = OutputFormatBuilder::default();
        let mut no_config = false;
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let flag = flag.to_str().ok_or("option must be UTF-8")?;
            match flag {
                "--stdin" => {
                    if stdin {
                        return Err(CliError::argument("duplicate option: --stdin"));
                    }
                    stdin = true;
                }
                "--json" | "--stream" | "--stream-json" => {
                    format_builder.set_flag(flag)?;
                }
                "--output-format" => {
                    format_builder.set_output_format(&mut args)?;
                }
                "--no-config" => {
                    if no_config {
                        return Err(CliError::argument("duplicate option: --no-config"));
                    }
                    no_config = true;
                }
                "--no-skills" => {
                    if no_skills {
                        return Err(CliError::argument("duplicate option: --no-skills"));
                    }
                    no_skills = true;
                }
                "--no-agents" => {
                    if no_agents {
                        return Err(CliError::argument("duplicate option: --no-agents"));
                    }
                    no_agents = true;
                }
                "--code-execution" => {
                    if code_execution {
                        return Err(CliError::argument("duplicate option: --code-execution"));
                    }
                    code_execution = true;
                }
                "--no-code-execution" => {
                    if no_code_execution {
                        return Err(CliError::argument("duplicate option: --no-code-execution"));
                    }
                    no_code_execution = true;
                }
                "--web-search" => {
                    if web_search {
                        return Err(CliError::argument("duplicate option: --web-search"));
                    }
                    web_search = true;
                }
                "--no-web-search" => {
                    if no_web_search {
                        return Err(CliError::argument("duplicate option: --no-web-search"));
                    }
                    no_web_search = true;
                }
                "--trust-workspace-mcp" => {
                    return Err(CliError::argument(
                        "--trust-workspace-mcp cannot be used with transient tars run; use a persistent session or tars -p --resume",
                    ));
                }
                "--trust-workspace-config" => {
                    return Err(CliError::argument(
                        "--trust-workspace-config cannot be used with transient tars run; use a persistent session or tars -p --resume",
                    ));
                }
                "--skill-dir" => {
                    let value = args
                        .next()
                        .ok_or_else(|| CliError::argument("option --skill-dir requires a value"))?;
                    if value.is_empty() {
                        return Err(CliError::argument("option --skill-dir must not be empty"));
                    }
                    skill_dirs.push(PathBuf::from(value));
                }
                "--image" => {
                    let value = args
                        .next()
                        .ok_or_else(|| CliError::argument("option --image requires a value"))?;
                    if value.is_empty() {
                        return Err(CliError::argument("option --image must not be empty"));
                    }
                    images.push(PathBuf::from(value));
                }
                "--provider"
                | "--model"
                | "--credential"
                | "--api-key-env"
                | "--endpoint"
                | "--input"
                | "--workspace"
                | "--tools"
                | "--command-network"
                | "--mcp"
                | "--load"
                | "--save"
                | "--timeout-secs"
                | "--config"
                | "--profile"
                | "--max-output-tokens"
                | "--max-tokens"
                | "--reasoning-effort"
                | "--effort"
                | "--extra-body"
                | "--extra-tools"
                | "--render-options"
                | "--max-model-attempts"
                | "--context-window"
                | "--auto-compact"
                | "--prompt-cache"
                | "--tool-search"
                | "--permission-mode"
                | "--system"
                | "--system-file"
                | "--dynamic-context"
                | "--dynamic-context-file" => {
                    let (canonical, raw_flag) =
                        configuration::canonical_and_raw_flag(flag).expect("matched run flag");
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen_flags,
                        canonical,
                        raw_flag,
                        &mut args,
                    )?;
                }
                other => {
                    return Err(CliError::argument(format!(
                        "unknown option: {}",
                        escape_untrusted_text(other)
                    )));
                }
            }
        }
        let code_execution_enabled =
            configuration::resolve_code_execution(code_execution, no_code_execution)?;
        let web_search_enabled = configuration::resolve_web_search(web_search, no_web_search)?;
        let resolved = configuration::ResolvedCliConfig::load(&values, no_config)?;
        let definition = resolved.build_definition(
            &values,
            PreludeCliOptions {
                skill_dirs,
                no_skills,
                no_agents,
            },
            code_execution_enabled,
            web_search_enabled,
            false,
        )?;
        let external_tools = resolved.external_tools();
        let input = configuration::string(&values, "--input")?;
        super::managed_execution::validate_prompt_options(
            input.as_deref(),
            stdin,
            !images.is_empty(),
        )?;
        Ok(Self {
            definition,
            external_tools,
            model_profiles: resolved.model_profiles,
            web_search: resolved.web_search,
            session_id_header: resolved.session_id_header,
            coordinator: resolved.coordinator,
            user_rules_path: resolved.user_rules_path,
            credentials_path: resolved.credentials_path,
            input,
            stdin,
            images,
            load: values.get("--load").map(PathBuf::from),
            save: values.get("--save").map(PathBuf::from),
            output_format: format_builder.build(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::RunOptions;
    use std::ffi::OsString;
    use tars_kernel::definition::WorkspaceTool;

    fn parse_err(extra: &[&str]) -> String {
        let mut raw = vec![
            "--no-config",
            "--provider",
            "openai-chat",
            "--model",
            "fixture-model",
            "--api-key-env",
            "PATH",
        ];
        raw.extend_from_slice(extra);
        let owned: Vec<OsString> = raw.into_iter().map(OsString::from).collect();
        let err = RunOptions::parse(&owned).err().expect("parse must fail");
        assert!(
            err.is_argument(),
            "expected argument error: {}",
            err.message()
        );
        err.message().to_owned()
    }

    #[test]
    fn run_options_rejects_malformed_flags_timeouts_and_tool_selections_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().to_str().unwrap();
        let missing = dir.path().join("missing");

        assert!(parse_err(&[]).contains("--input") || parse_err(&[]).contains("prompt"));
        let both = parse_err(&["--input", "a", "--stdin"]);
        assert!(
            both.contains("--input") && both.contains("--stdin"),
            "{both}"
        );
        assert!(
            parse_err(&["--input", "a", "--json", "--json"]).contains("duplicate option: --json")
        );
        assert!(parse_err(&["--input", "a", "--timeout-secs", "0"]).contains("timeout"));
        assert!(parse_err(&["--input", "a", "--timeout-secs", "86401"]).contains("timeout"));
        assert!(parse_err(&["--input", "a", "--trust-workspace-rules"]).contains("unknown option"));
        assert!(
            parse_err(&["--input", "a", "--trust-workspace-mcp"]).contains("--trust-workspace-mcp")
        );
        assert!(
            parse_err(&["--input", "a", "--trust-workspace-config"])
                .contains("--trust-workspace-config")
        );
        assert!(
            parse_err(&[
                "--input",
                "a",
                "--workspace",
                missing.to_str().unwrap(),
                "--tools",
                "read_file"
            ])
            .contains("workspace")
        );
        assert!(
            parse_err(&[
                "--input",
                "a",
                "--workspace",
                ws,
                "--tools",
                "read_file,read_file"
            ])
            .contains("duplicate")
        );

        let bad_tool = parse_err(&[
            "--input",
            "a",
            "--workspace",
            ws,
            "--tools",
            "list_directory,bogus",
        ]);
        for tool in WorkspaceTool::ALL {
            assert!(
                bad_tool.contains(tool.name()),
                "missing {}: {bad_tool}",
                tool.name()
            );
        }
    }
}
