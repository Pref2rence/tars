# Command-line interface (CLI)

The unified `tars` binary launches the interactive TUI when invoked in a TTY without a subcommand (or prints help and exits `0` when non-TTY), and provides scriptable subcommands for automation and administration.

Inspect full flags and options at any level with `tars --help` or `tars <subcommand> --help`.

## Command summary

| Command | Purpose |
| --- | --- |
| `tars [options]` | Launch the interactive TUI (see [TUI guide](tui.md)) |
| `tars -p [prompt] [options]` | Headless print mode (transient one-shot or `-c` / `--resume` continuation) |
| `tars run [options]` | Explicit transient execution with `--input`/`--stdin`/`--image` and `--load`/`--save` |
| `tars session <subcommand>` | `create`, `run`, `list`, `show`, `history`, `compact`, `repair`, `rename`, `fork`, `rewind`, `export-materials`, `export-markdown`, `import-legacy`, `delete` |
| `tars auth <subcommand>` | Manage `0600` `credentials.toml` (`set`, `list`, `remove`, `path`) |
| `tars mcp <subcommand>` | Manage `mcp.json` (`list`, `add`, `remove`, `test`) |
| `tars trust <subcommand>` | `list` or `revoke` folder-level workspace trust |
| `tars tools <subcommand>` | Check external `rg` (`status`) or install SHA-256-verified binary (`install rg`) |
| `tars doctor [options]` | Read-only, zero-network environment and config diagnostics |
| `tars completions <shell>` | Generate static shell completions (`bash`, `zsh`, `fish`) |
| `tars update [--yes]` | Upgrade `tars` in place from the latest verified GitHub release |

## Credentials (`tars auth`)

TARS never implicitly reads `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` from the shell environment. Store secrets in `0600` `credentials.toml`—or pass `--api-key-env <VAR>` explicitly for headless/CI runs (`--credential` and `--api-key-env` are mutually exclusive).

```sh
tars auth set work                              # interactive no-echo TTY prompt
printf '%s\n' "$CI_TOKEN" | tars auth set ci --stdin
tars auth list --json
tars auth remove ci
```

Passing a plaintext secret as a positional CLI argument or passing `--no-config` with `tars auth` exits `2`.

## Headless print mode (`tars -p`)

```sh
tars -p --profile fast "Summarize this repo"
git diff | tars -p --profile fast --stream "Review this diff"
tars -p --no-config --provider openai-responses --model "$MODEL_ID" --api-key-env CI_API_KEY "Inspect"
tars -p -c "Follow up on the previous turn"
tars -p --resume "$PREFIX" --store ./data --effort high "Continue"
tars -p -- --prompt-starting-with-dash
```

Key behaviors:
- When `stdin` is non-TTY and neither `--input` nor `--stdin` is passed, `tars -p` reads `stdin` to EOF, appends it to any positional prompt, and disables interactive stdio approvals and `ask_user` so pipelines never block waiting on `stdin`.
- `-c`/`--continue` and `--resume <id|prefix|latest>` reuse the persistent `session run` lifecycle and reject create-only flags (`--model`, `--workspace`, etc.) with exit `2`.
- `tars -p`, `tars run`, and `tars session run` share `--output-format text|json|stream-json`, `--json`, `--stream`, and `--stream-json` (emitting `server_tool_delta` and `citations` when returned by native server tools).
- Transient/session creation supports `--web-search` / `--no-web-search` and `--extra-tools <json-array>` for provider-native tools (`web_search`, `web_search_20250305`).

## Transient and persistent sessions

- **Transient (`tars run`)**: keeps no SQLite record (`17` retained works for 1 turn + up to 16 background-agent wakeups), trims frames only if `context_window` is known, and never trusts `.tars/` workspace configs.
- **Persistent (`tars session`)**: stored in `<store>/tars.db` with `<store>/locks/<uuid>.lock` write locks. Selectors accept a full UUID, exact `latest`, or an ASCII case-insensitive unique prefix.
  - Lock-free read-only commands (`list`, `show`, `history`, `export-markdown`) work without credentials or write locks.
  - Mutating commands (`run`, `compact`, `repair`, `rename`, `fork`, `rewind`, `delete`) acquire the session write lock; `session run` waits for child tasks and reactive wakeups to settle before saving and closing.
  - Pass `--trust-workspace-rules`, `--trust-workspace-agents`, or `--trust-workspace-mcp` to `session create`, `session run`, or `tars -p --resume` for non-interactive `.tars/` trust.

```sh
tars session create --store ./data --provider openai-chat --model "$MODEL_ID" --json
tars session run latest --store ./data --input 'Continue' --stream
tars session rewind "$PREFIX" --store ./data --turn 2 --mode both
tars session export-markdown "$PREFIX" --store ./data --output transcript.md
```

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Completed cleanly (`tars doctor` passed with zero failures) |
| `1` | Execution, configuration, save, or diagnostic failure (unreadable history/export still outputs readable parts first) |
| `2` | Invalid or conflicting CLI flags (including disallowed `--effort` or `--no-config` violations) |
| `124` | Work deadline (`--timeout-secs`) exceeded |
| `130` | Cancelled by `Ctrl-C` / `SIGINT` |

For persistence, locking, and repair contracts, see [Session lifecycle](session-lifecycle.md) and [Interrupted-session repair](session-continuation.md).
