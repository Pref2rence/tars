//! Headless `tars -p` / `tars --print` argument parsing and execution.

mod parse;
#[cfg(test)]
mod tests;

pub(in crate::cli) use parse::{PrintCommand, ResumePrintOptions, is_print_invocation};

use super::execute::{TransientRunRequest, early_failure_with_format, run_transient};
use super::io::{failure, output};
use super::managed_execution;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use tars_app::application::{SessionHost, SessionSelectorError};

pub(super) const HELP: &str = "Run TARS headlessly for scripting and one-shot prompts

Usage: tars -p [prompt] [options]
       tars -p (-c | --resume <id|prefix|latest>) [prompt] [options]

Input:
  [prompt]            Optional positional prompt (use -- before prompts starting with -)
  --input TEXT        Explicit prompt text (conflicts with positional prompt and --stdin)
  --stdin             Read UTF-8 prompt from stdin until EOF (conflicts with positional prompt)
  --image PATH        Attach a local PNG/JPEG/GIF/WebP image (repeatable, max 8)
  When stdin is piped without --input or --stdin, stdin is read automatically and
  combined with any positional prompt as \"<prompt>\\n\\n<stdin>\". Interactive
  stdio approval prompts are disabled whenever piped stdin is consumed.

Resume options:
  -c, --continue      Continue the most recently updated saved session (same as --resume latest)
  --resume SELECTOR   Continue a saved session by ID, unique prefix, or 'latest'
  --store DIR         Session store directory (defaults to configured or $TARS_HOME/data)
  --trust-workspace-rules   Trust allow rules in <workspace>/.tars/permissions.toml
  --trust-workspace-agents  Trust workspace agent presets in <workspace>/.tars/agents/
  --trust-workspace-mcp     Trust workspace MCP servers in <workspace>/.tars/mcp.json
  --trust-workspace-config  Trust workspace selector in <workspace>/.tars/workspace.toml
  --recovery-dir DIR  Material recovery directory if saving fails

Output format options:
  --json              Output a single structured JSON result object
  --stream            Stream incremental text to stdout and status lines to stderr
  --stream-json       Stream NDJSON progress events and terminal result to stdout
  --output-format FMT text | json | stream-json (conflicts with --json/--stream/--stream-json)

Transient model & tool options (cannot be used with -c / --resume):
  --provider, --model, --profile, --credential, --api-key-env, --endpoint,
  --timeout-secs, --max-output-tokens (--max-tokens), --extra-body,
  --extra-tools, --web-search, --no-web-search, --render-options,
  --max-model-attempts, --context-window, --auto-compact, --prompt-cache,
  --tool-search, --code-execution, --no-code-execution, --workspace, --tools,
  --command-network, --mcp, --system, --system-file, --dynamic-context,
  --dynamic-context-file, --skill-dir, --no-skills, --no-agents, --load, --save

Common options:
  --reasoning-effort, --effort  off | low | medium | high | xhigh | max | default
  --permission-mode   read-only | ask | workspace-access | full-access
  --config FILE       Shared TOML configuration file
  --no-config         Ignore global configuration (requires --store with -c/--resume)
  -h, --help          Show this help
";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct PreparedPrintInput {
    pub input: Option<String>,
    pub used_stdin_input: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PrintInputError {
    Argument(&'static str),
    Io(&'static str),
}

pub(super) fn prepare_print_input(
    positional: Option<String>,
    input_flag: Option<String>,
    stdin_flag: bool,
    has_images: bool,
    stdin_is_terminal: bool,
    reader: &mut dyn Read,
) -> Result<PreparedPrintInput, PrintInputError> {
    if stdin_flag {
        let mut text = String::new();
        reader
            .read_to_string(&mut text)
            .map_err(|_| PrintInputError::Io("cannot read UTF-8 stdin"))?;
        if text.trim().is_empty() {
            if has_images {
                return Ok(PreparedPrintInput {
                    input: None,
                    used_stdin_input: true,
                });
            }
            return Err(PrintInputError::Argument("input must not be blank"));
        }
        return Ok(PreparedPrintInput {
            input: Some(text),
            used_stdin_input: true,
        });
    }

    if let Some(text) = input_flag {
        if text.trim().is_empty() {
            if has_images {
                return Ok(PreparedPrintInput {
                    input: None,
                    used_stdin_input: false,
                });
            }
            return Err(PrintInputError::Argument("input must not be blank"));
        }
        return Ok(PreparedPrintInput {
            input: Some(text),
            used_stdin_input: false,
        });
    }

    if !stdin_is_terminal {
        let mut stdin_text = String::new();
        reader
            .read_to_string(&mut stdin_text)
            .map_err(|_| PrintInputError::Io("cannot read UTF-8 stdin"))?;
        let stdin_blank = stdin_text.trim().is_empty();
        return match (positional, stdin_blank) {
            (Some(p), true) => {
                if p.trim().is_empty() {
                    if has_images {
                        Ok(PreparedPrintInput {
                            input: None,
                            used_stdin_input: true,
                        })
                    } else {
                        Err(PrintInputError::Argument("input must not be blank"))
                    }
                } else {
                    Ok(PreparedPrintInput {
                        input: Some(p),
                        used_stdin_input: true,
                    })
                }
            }
            (Some(p), false) => {
                let combined = if p.trim().is_empty() {
                    stdin_text
                } else {
                    format!("{p}\n\n{stdin_text}")
                };
                Ok(PreparedPrintInput {
                    input: Some(combined),
                    used_stdin_input: true,
                })
            }
            (None, true) => {
                if has_images {
                    Ok(PreparedPrintInput {
                        input: None,
                        used_stdin_input: true,
                    })
                } else {
                    Err(PrintInputError::Argument("input must not be blank"))
                }
            }
            (None, false) => Ok(PreparedPrintInput {
                input: Some(stdin_text),
                used_stdin_input: true,
            }),
        };
    }

    match positional {
        Some(p) if !p.trim().is_empty() => Ok(PreparedPrintInput {
            input: Some(p),
            used_stdin_input: false,
        }),
        Some(_) | None if has_images => Ok(PreparedPrintInput {
            input: None,
            used_stdin_input: false,
        }),
        Some(_) => Err(PrintInputError::Argument("input must not be blank")),
        None => Err(PrintInputError::Argument(
            "provide a prompt argument, --input, --stdin, or --image",
        )),
    }
}

pub(super) fn run(command: PrintCommand) -> ExitCode {
    match command {
        PrintCommand::Help => output(HELP),
        PrintCommand::Transient(opts) => {
            let has_images = !opts.images.is_empty();
            let stdin = io::stdin();
            let stdin_is_terminal = stdin.is_terminal();
            let mut lock = stdin.lock();
            let prepared_input = match prepare_print_input(
                opts.positional,
                opts.input,
                opts.stdin,
                has_images,
                stdin_is_terminal,
                &mut lock,
            ) {
                Ok(prepared) => prepared,
                Err(PrintInputError::Argument(msg)) => {
                    let _ = writeln!(io::stderr().lock(), "TARS: {msg}. Use tars -p --help.");
                    return ExitCode::from(2);
                }
                Err(PrintInputError::Io(msg)) => {
                    return early_failure_with_format(opts.output_format, msg);
                }
            };
            drop(lock);
            run_transient(TransientRunRequest {
                definition: opts.definition,
                external_tools: opts.external_tools,
                model_profiles: opts.model_profiles,
                web_search: opts.web_search,
                session_id_header: opts.session_id_header,
                coordinator: opts.coordinator,
                user_rules_path: opts.user_rules_path,
                credentials_path: opts.credentials_path,
                input: prepared_input.input,
                used_stdin_input: prepared_input.used_stdin_input,
                images: opts.images,
                load: opts.load,
                save: opts.save,
                output_format: opts.output_format,
            })
        }
        PrintCommand::Resume(opts) => run_resume(*opts),
    }
}

fn run_resume(opts: ResumePrintOptions) -> ExitCode {
    let prepared_images = match managed_execution::prepare_images(&opts.images) {
        Ok(images) => images,
        Err(error) => return early_failure_with_format(opts.output_format, &error),
    };
    let stdin = io::stdin();
    let stdin_is_terminal = stdin.is_terminal();
    let mut lock = stdin.lock();
    let prepared_input = match prepare_print_input(
        opts.positional,
        opts.input,
        opts.stdin,
        !prepared_images.is_empty(),
        stdin_is_terminal,
        &mut lock,
    ) {
        Ok(prepared) => prepared,
        Err(PrintInputError::Argument(msg)) => {
            let _ = writeln!(io::stderr().lock(), "TARS: {msg}. Use tars -p --help.");
            return ExitCode::from(2);
        }
        Err(PrintInputError::Io(msg)) => {
            return early_failure_with_format(opts.output_format, msg);
        }
    };
    drop(lock);

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return failure(error),
    };
    let (code, abandoned) = runtime.block_on(async move {
        let host = SessionHost::new(Some(opts.store.clone()));
        let conversation_id = match host.resolve_session_selector(&opts.selector).await {
            Ok(id) => id,
            Err(SessionSelectorError::EmptySelector) => {
                let _ = writeln!(
                    io::stderr().lock(),
                    "TARS: session selector must not be empty. Use tars -p --help."
                );
                return (ExitCode::from(2), false);
            }
            Err(error) => {
                return (
                    early_failure_with_format(opts.output_format, &error.to_string()),
                    false,
                );
            }
        };
        super::session::run_saved_with_format(
            opts.store,
            conversation_id.as_str().to_owned(),
            opts.external_tools,
            opts.model_profiles,
            opts.web_search,
            opts.session_id_header,
            opts.coordinator,
            opts.user_rules_path,
            opts.credentials_path,
            opts.trust_workspace_rules,
            opts.trust_workspace_agents,
            opts.trust_workspace_mcp,
            opts.trust_workspace_config,
            prepared_input.input,
            prepared_input.used_stdin_input,
            prepared_images,
            opts.permission_mode,
            opts.reasoning_effort,
            opts.recovery_dir,
            opts.output_format,
        )
        .await
    });
    if abandoned {
        runtime.shutdown_background();
    }
    code
}
