# Command-line interface (CLI)

The unified `tars` binary launches the interactive TUI when invoked in a TTY without a subcommand (or prints help and exits `0` when non-TTY), and provides scriptable subcommands for automation and administration.

Inspect full flags and options at any level with `tars --help` or `tars <subcommand> --help`.

## Command summary

| Command | Purpose |
| --- | --- |
| `tars [options]` | Launch the interactive TUI (see [TUI guide](tui.md)) |
| `tars -p [prompt] [options]` | Headless print mode (transient one-shot or `-c` / `--resume` continuation) |
| `tars acp [options]` | Run as a local Agent Client Protocol v1 agent over stdio (preview) |
| `tars run [options]` | Explicit transient execution with `--input`/`--stdin`/`--image` and `--load`/`--save` |
| `tars session <subcommand>` | `create`, `run`, `list`, `show`, `history`, `compact`, `repair`, `rename`, `fork`, `rewind`, `export-materials`, `export-markdown`, `import-legacy`, `delete` |
| `tars auth <subcommand>` | Manage `0600` `credentials.toml` (`set`, `list`, `remove`, `path`) |
| `tars mcp <subcommand>` | Manage `mcp.json` (`list`, `add`, `remove`, `test`) |
| `tars trust <subcommand>` | `list` or `revoke` folder-level workspace trust |
| `tars tools <subcommand>` | Check external `rg` (`status`) or install SHA-256-verified binary (`install rg`) |
| `tars doctor [options]` | Read-only, zero-network environment and config diagnostics |
| `tars completions <shell>` | Generate static shell completions (`bash`, `zsh`, `fish`) |
| `tars update [--yes]` | Upgrade `tars` in place from the latest verified GitHub release |

## Editor integration (`tars acp`, preview)

A failed model call can emit a `Turn stopped: model_failed/<kind>` warning before the prompt error. The suffix is the model error category from JSON output. Raw provider details are omitted. Older agents may emit just `Turn stopped: model_failed`.

Configure a trusted ACP client to launch `tars` with arguments `["acp"]`. To select a named profile, use `["acp", "--profile", "work"]`. The editor process needs access to your usual TARS configuration and credentials. For a separate store, add `--store DIR`. With `--no-config`, supply a store, provider, model and explicit credential environment variable.

The client owns stdin. Stdout carries newline-delimited JSON-RPC only. Diagnostics go to stderr. Initialize with protocol version 1, then send `session/new` with an absolute directory in `cwd` and an empty `mcpServers` array. Use the returned session ID for `session/prompt` and `session/cancel`. Each connection can hold multiple persistent sessions, with one active prompt per session. Closing stdin cancels active work and attempts to save and close sessions. Shutdown is bounded to 15 seconds and reports failure with exit code 1.

For optional read-only session diagnostics, set `clientCapabilities._meta["tars.dev/sessionRuntime"]` to the number `1`. Only if TARS echoes it in `agentCapabilities._meta`, call `_tars/session/runtime` with `{"sessionId":"…"}` for an open idle session. The result includes the session ID, available skill count, loaded skill names, MCP IDs with enabled and ready flags and tool counts, active background task count, and estimated context tokens by category when available. Each list is limited to 128 entries with a shared `truncated` flag. The snapshot excludes instruction bodies, MCP addresses, headers and failure details.

Clients can independently offer `clientCapabilities._meta["tars.dev/sessionActivity"] = 1`. When echoed, TARS sends `_tars/session/activity` notifications with `sessionId` and `backgroundTasks` at prompt start and on count changes sampled every 500 ms during the prompt. Short tasks can fall between samples. Use the session runtime snapshot after the prompt for the final count.

Clients can also offer `clientCapabilities._meta["tars.dev/workspaceTrust"] = 1`. When echoed, `_tars/session/runtime` includes a bounded `workspace` summary with `defaultProfile`, `systemPromptMode`, available Agent Profile names, and per-artifact trust states (`workspaceConfig`, `workspaceAgents`, `permissionsToml`, `workspaceMcp`, and folder-trusted `commands`) without secrets, absolute paths, or instruction bodies. To confirm trust for one content-pinned artifact at a time, call `_tars/workspace/trust` with `{"sessionId":"…","artifact":"workspace_config"|"workspace_agents"|"permissions_toml"|"workspace_mcp","sha256":"<64-char-hex>"}`. TARS verifies the live on-disk SHA-256 (TOCTOU check), rejects symlinks and malformed files fail-closed, never grants folder trust, and never mutates global `config.toml`. On `session/new`, `tars acp` resolves `<cwd>/.tars/workspace.toml` and `default_profile` per session against `workspace_trust` (inactive until trusted, even for folder-trusted workspaces). Optional `--trust-workspace-config` and `--trust-workspace-agents` startup flags (disabled by default) explicitly trust present valid artifacts on `session/new`. Model Profile selection (`model`, `thought_level`, `mode`) via `session/set_config_option` stays orthogonal to the active Agent Profile.

- Text, resource links, embedded text and base64 images are supported. Resource links are passed as text without fetching the URI. Images use the same format and size checks as CLI image input.
- TARS streams messages, reasoning when provided, and tool status via `session/update`. With model retries enabled, text waits until the model output is accepted. An incomplete stream or failed save can produce a request error. Check the saved session before retrying a prompt with side effects.
- Tool declarations precede approval requests. Live calls and saved history use the same block ID. If concurrent turns reuse a block ID during a prompt, the later declaration includes its turn ID. Rejected, cancelled, timed-out and unconfirmed calls appear as failed. A failed status does not rule out side effects.
- For live MCP approval, the ACP editor receives the complete argument object in `session/request_permission` under `toolCall.rawInput`. The display preview truncates at a UTF-8 boundary after at most 1024 bytes. Check the full object before granting permission. Only use an editor you trust with these arguments.
- After a turn settles and saves, the editor can receive committed results for the main agent’s workspace, command, code, search and MCP calls. These can contain file text or command output. TARS sends `rawInput` only for a complete matching argument preview. It omits `rawOutput` for shortened, spilled or over-16-KiB JSON results. Cancelled turns and history replay omit these extra details.
- A `max_tokens` stop can include partial live text. That text is absent from saved history. A model refusal returns `refusal`, and a round or tool-call limit returns `max_turn_requests`.
- Successful new files up to 16 KiB can appear as native diffs. Existing files use the unified diff from the approval preview when available. TARS never rereads a file to reconstruct old content.
- With a known `context_window`, TARS reports estimated tokens for the next request and window size in `usage_update` when opening a session, switching models and completing turns. It omits cost. Advertise `clientCapabilities.session.compaction` for live compaction status and `clientCapabilities.session.notices` for warnings such as temporary request trimming. History replay omits these events.
- Custom Markdown prompts appear in the editor’s slash menu after opening a session. For example, put `Review $1` in `commands/review.md` next to the active config and send `/review src`. Trusted workspace commands in `.tars/commands/` override user commands. TARS checks folder trust again on invocation. Reopen the session to refresh menu entries.
- Only the first prompt block can invoke a command and it must be text starting with `/name`. TARS expands `$1` through `$9` and `$ARGUMENTS` once, preserves attachments and saves the expanded prompt. Unknown commands stay literal. Templates never run a shell. TUI shortcuts are not advertised.
- Each new session starts in `ask` with the platform's interactive tool set. Pass `--tools` to override it. TARS uses its own workspace tools and sandbox. Approvals go through `session/request_permission`. Cancelling a prompt cannot undo completed operations.
- File writes and MCP calls offer one-time approval or rejection. MCP approval previews show up to 1,024 bytes of JSON plus an ellipsis when shortened. Only complete argument objects appear as structured input.
- For eligible commands, the editor also offers [prefix rules](workspace-tools.md) for the open session or workspace. Session grants expire on close. Workspace grants write to `.tars/permissions.toml` and require an absent or trusted rules file. Check the scope carefully, especially for commands outside the sandbox. Cancelling an approval or selecting an unknown option denies the request.
- When cancellation leaves unmatched tool calls, the next prompt uses [session repair](session-continuation.md). Safe repairs are automatic. TARS requests one-time approval if the previous operation may have changed files or external state. Declining keeps the history and cancels the new prompt. Repair never replays the command.
- Only connect a trusted editor. It chooses the workspace and can change permissions through `session/set_mode` or the `mode` configuration option, including `full-access`. Workspace trust follows existing TARS store decisions.
- While idle, use the editor’s `model` and `thought_level` selectors to change the session through `session/set_config_option`. Model choices include the original session settings and models listed in local profiles. A saved override that no longer matches a profile appears separately. The model selector is hidden when there is only one choice. Switching profiles can send conversation history to a different provider on the next turn.
- Reasoning levels follow the active model’s configured limits. Choose `default` to restore its configured effort or `off` to disable reasoning. TARS returns the full options after saving each change. Reopening uses the saved settings even if the profile changes.
- Client MCP servers are disabled by default. Enable only the transports needed by a trusted editor and project. **Servers start before tool approval**. Tool calls follow the session permission mode. Use a unique TARS id per server (1–16 lowercase ASCII letters, digits or hyphens).
- `--allow-client-mcp` permits **arbitrary unsandboxed local programs** supplied by the editor. Each stdio server needs an absolute executable path. Pass credentials through environment variables.
- `--allow-client-http-mcp` separately permits Streamable HTTP connections to editor-selected endpoints, including local network services. Use HTTPS for credentials. URLs cannot contain credentials, queries or fragments. Supply authentication in headers. Duplicate header names, transport-managed headers and SSE servers are rejected.
- A client can set `_meta["tars.dev/toolBudget"]` on each HTTP or stdio MCP server to `{"pinned":["canvas__context","board__read"],"maxDynamic":8}`. Use up to 16 unique server-local names and a dynamic limit of 1–64. Supply it again on load or resume. The budget forces deferred loading unless the session has disabled tool search. It does not grant permission to call any tool. See [tool search](workspace-tools.md#deferred-mcp-tool-search-tool_search).
- Arguments, environment variables and headers are literal and stay out of the saved session definition. Use only trusted servers that keep credentials out of descriptions and results. TARS masks exact echoed values of at least four bytes, including the token in an Authorization header. Short or transformed values can escape masking.
- A trusted editor can list workspace sessions in the selected store, including sessions from other TARS interfaces. Use a dedicated `--store DIR` to isolate them. `session/list` optionally filters by absolute `cwd` and returns a single page. `session/set_title` renames a saved or open session.
- `session/close` cancels active work, waits for the prompt to finish and saves before releasing the session lock. Closing again is harmless. A failed save does not count as a successful close.
- **A trusted editor can permanently delete inactive workspace sessions in the selected store**, including sessions created outside the editor. Use a separate `--store DIR` to isolate them. `session/delete` requires an exact session ID and refuses open or locked sessions. Repeating a deletion is harmless. Deleting history leaves workspace files and trust decisions in place.
- Reopen with the saved `sessionId`, matching absolute `cwd` and fresh `mcpServers`. TARS keeps the saved model, tools and permission policy. A live upgrade to full access from ask expires on reopen. Another writer must release its lock first. For an already open session the MCP configuration must match.
- `session/load` replays user and assistant messages, images and tool statuses before replying. It expands compacted history and fails if required records cannot be read. It omits internal instructions, sealed reasoning and raw tool outputs. `session/resume` sends no history. Neither executes previous tool calls.
- To enable `ask_user`, advertise `{"elicitation":{"form":{}}}` in `clientCapabilities` during initialization. TARS sends one `elicitation/create` form per call. Declining, dismissing or sending invalid answers cancels the clarification. Use `session/cancel` to stop the turn. TARS saves answers and sends them to the model. Never enter secrets.
- This preview rejects additional workspace roots and custom system prompts. After disconnecting, inspect a saved conversation using `tars session show <session-id>` or resume it using `tars -r <session-id>` with the same store.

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
- Transient/session creation supports `--web-search` / `--no-web-search`, `--tool-search auto|always|off` (default `auto`), and `--extra-tools <json-array>` for provider-native tools (`web_search`, `web_search_20250305`).

## Transient and persistent sessions

- **Transient (`tars run`)**: keeps no SQLite record (`17` retained works for 1 turn + up to 16 background-agent wakeups), trims frames only if `context_window` is known, and never trusts `.tars/` workspace configs.
- **Persistent (`tars session`)**: stored in `<store>/tars.db` with `<store>/locks/<uuid>.lock` write locks. Selectors accept a full UUID, exact `latest`, or an ASCII case-insensitive unique prefix.
  - Lock-free read-only commands (`list`, `show`, `history`, `export-markdown`) work without credentials or write locks.
  - Mutating commands (`run`, `compact`, `repair`, `rename`, `fork`, `rewind`, `delete`) acquire the session write lock; `session run` waits for child tasks and reactive wakeups to settle before saving and closing.
  - Pass `--trust-workspace-rules`, `--trust-workspace-agents`, `--trust-workspace-mcp`, or `--trust-workspace-config` to `session create`, `session run`, or `tars -p --resume` for non-interactive `.tars/` trust (transient `tars run` rejects `--trust-workspace-mcp` and `--trust-workspace-config` with exit `2`).
  - `tars doctor` reports each `.tars/` asset's actual trust mechanism without creating `tars.db` or migrating schema v9 DBs: content-pinned (`workspace.toml`, `agents/*.md`, `permissions.toml`, `mcp.json`), folder-trusted (`commands/*.md`), and discovery-toggle (`skills/`), plus resolution order and remediation hints.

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
