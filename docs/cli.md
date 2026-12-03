# Command-line interface (CLI)

The unified `tars` binary launches the interactive TUI when invoked in a terminal without a subcommand, or runs scriptable subcommands for headless automation, session management, credentials, MCP servers, workspace trust, external tools, and diagnostics.

Inspect live help at any level with `tars --help` or `tars <subcommand> --help`.

## Command summary

| Command | Purpose |
| --- | --- |
| `tars [options]` | Launch the interactive TUI (see [TUI guide](tui.md)) |
| `tars -p [prompt] [options]` | Headless print mode (one-shot or `-c`/`--resume` continuation) |
| `tars run [options]` | Explicit transient one-shot execution with optional `--load`/`--save` |
| `tars session <subcommand>` | Create, run, inspect, compact, rewind, fork, rename, delete, or export SQLite sessions |
| `tars auth <subcommand>` | Manage isolated `0600` credentials in `credentials.toml` |
| `tars mcp <subcommand>` | List, add, remove, or probe MCP servers in `mcp.json` |
| `tars trust <subcommand>` | List or revoke trusted workspace folders |
| `tars tools <subcommand>` | Check external `rg` status or install the SHA-256-verified binary |
| `tars doctor [options]` | Run read-only, zero-network environment and configuration diagnostics |
| `tars completions <shell>` | Generate static completions for `bash`, `zsh`, or `fish` |

## Credentials (`tars auth`)

TARS stores API keys in an isolated `0600` `credentials.toml` alongside `config.toml` and does **not** implicitly read `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` from your shell environment.

```sh
# Interactive TTY prompt (no echo)
tars auth set work

# Non-interactive pipe via --stdin (plaintext secrets are never accepted as CLI flags)
printf '%s\n' "$CI_TOKEN" | tars auth set ci --stdin

# List stored credential names or print the resolved store path
tars auth list --json
tars auth path
tars auth remove ci
```

For CI or headless automation without `credentials.toml`, pass `--api-key-env <VAR>` (or set `api_key_env = "<VAR>"` in `config.toml`). `--no-config` is rejected on `tars auth`.

## Headless print mode (`tars -p` / `--print`)

`tars -p` runs headlessly for shell pipelines, scripts, and CI:

```sh
# One-shot with a named credential or explicit env var
tars -p --provider openai-responses --model "$MODEL_ID" --credential work "Summarize the workspace layout"
tars -p --no-config --provider openai-responses --model "$MODEL_ID" --api-key-env CI_API_KEY "Summarize the workspace layout"

# Combine piped stdin automatically with a prompt, or pass prompts starting with `-` after `--`
git diff | tars -p --profile fast "Review this diff"
tars -p -- -explain-this-flag

# Streaming text (--stream) or NDJSON events (--stream-json / --output-format stream-json)
tars -p --profile fast --stream "Write a short checklist"
tars -p --profile fast --output-format stream-json "Inspect the repo"

# Persistent continuation (-c / --continue, or --resume <id|prefix|latest>)
tars -p -c "Follow up on the previous turn"
tars -p --resume "$SHORT_PREFIX" --store ./tars-data "Continue this session"

# Reasoning effort override (`off | low | medium | high | xhigh | max | default`; works in both transient and -c/--resume)
tars -p --effort high "Analyze edge cases carefully"
tars -p -c --effort default "Follow up using the profile default effort"
```

Key behaviors:
- When `stdin` is piped (non-TTY) without `--input` or `--stdin`, `tars -p` reads `stdin` until EOF, merges it with any positional prompt (`"<prompt>\n\n<stdin>"`), and disables interactive stdio approval/clarification prompts so pipelines never hang.
- `--reasoning-effort` (alias `--effort`) works across both transient `-p` runs and `-p -c` / `-p --resume` continuations (`default` clears any saved runtime override back to the profile default), validating against the model's `enabled_reasoning_efforts` (exiting `2` before sending requests when disallowed). Output token limits use `--max-output-tokens` (legacy alias `--max-tokens`; rejected if both are passed).
- `tars -p`, `tars run`, and `tars session run` share `--json` (`--output-format json`), `--stream`, and `--stream-json` (`--output-format stream-json`).

## Explicit transient runs (`tars run`)

`tars run` executes a single transient work (retaining up to `17` works for an initial turn plus up to `16` automatic idle wakeups) with explicit `--input` / `--stdin` / `--image` and optional detached context export/import:

```sh
tars run --provider openai-responses --model "$MODEL_ID" \
  --input 'Explain this design' --image diagram.png --save materials.json

printf 'Continue analyzing the material' | tars run \
  --provider openai-responses --model "$MODEL_ID" --stdin \
  --load materials.json --save materials.json --json
```

Transient runs also support `--workspace`, `--tools`, `--command-network`, `--mcp`, `--permission-mode`, `--code-execution` / `--no-code-execution`, `--no-skills`, `--no-agents`, `--system` / `--system-file`, and `--dynamic-context` / `--dynamic-context-file`.

## Persistent sessions (`tars session`)

Sessions are stored in `<store>/tars.db` (SQLite v3 WAL) with OS advisory write locks (`<store>/locks/<uuid>.lock`). Commands targeting a session accept a full UUID, exact lowercase `latest`, or an ASCII case-insensitive unique prefix:

```sh
# Create (does not call the model) and run
tars session create --store ./tars-data --provider openai-chat --model "$MODEL_ID" --json
tars session run latest --store ./tars-data --input 'Continue this session' --image screenshot.png --stream

# Inspect lock-free (no credentials required for list/show/history/export-markdown)
tars session list --store ./tars-data --json
tars session show "$SHORT_PREFIX" --store ./tars-data [--agent <id-or-name>] --json
tars session history "$SHORT_PREFIX" --store ./tars-data [--agent <id-or-name>] --last 5

# Maintain, rewind, fork, or export
tars session rename "$SHORT_PREFIX" --store ./tars-data --title 'Design review' --json
tars session fork "$SHORT_PREFIX" --store ./tars-data --title 'Alternative branch' --json
tars session compact "$SHORT_PREFIX" --store ./tars-data
tars session rewind "$SHORT_PREFIX" --store ./tars-data --list
tars session rewind "$SHORT_PREFIX" --store ./tars-data --turn 2 --mode both
tars session repair "$SHORT_PREFIX" --store ./tars-data --dry-run
tars session export-materials "$SHORT_PREFIX" --store ./tars-data --output exported.json --json
tars session export-markdown "$SHORT_PREFIX" --store ./tars-data --output transcript.md --json
tars session import-legacy --record old.json --store ./tars-data --json
tars session delete "$SHORT_PREFIX" --store ./tars-data --json
```

When reopening via `session run` (or `-p -c` / `-p --resume`), you can pass `--trust-workspace-rules`, `--trust-workspace-agents`, or `--trust-workspace-mcp` to explicitly trust workspace `.tars/` files non-interactively.

## MCP, trust, tools, diagnostics & completions

```sh
# Manage MCP servers (enforces ${VAR} placeholders for secrets)
tars mcp list --json
tars mcp add docs --url https://example.invalid/mcp --header 'Authorization=Bearer ${DOCS_MCP_TOKEN}'
tars mcp test docs --workspace .
tars mcp remove docs

# Manage workspace folder trust
tars trust list --json
tars trust revoke [DIR]

# Check or install external ripgrep (for search_text)
tars tools status
tars tools install rg [--yes]

# Read-only zero-network diagnostics & shell completions
tars doctor --json
tars completions zsh   # bash | zsh | fish
```

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Completed cleanly (`tars doctor` exited with zero failures) |
| `1` | Execution, configuration, save, or diagnostic failure |
| `2` | Invalid CLI arguments or conflicting flags |
| `124` | Work deadline (`--timeout-secs`) exceeded |
| `130` | Cancelled by `Ctrl-C` / `SIGINT` |

For detailed architecture and persistence guarantees behind CLI execution, see [Session lifecycle](session-lifecycle.md#6-cli-consumers).
