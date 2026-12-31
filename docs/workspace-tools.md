# Workspace tools

TARS provides 7 explicit workspace tools (`list_directory`, `read_file`, `search_text`, `find_files`, `write_file`, `edit_file`, `run_command`) plus 8 built-in companion tools (`recall`, `load_skill`, `run_code`, `read_command_output`, `stop_command`, `ask_user`, `web_search`, `tool_search`). Enabling a workspace enables **zero** tools unless explicitly selected by preset, TUI startup defaults, or CLI `--tools`.

## Tool categories and path boundaries

- **Handle-relative access**: `list_directory`, `read_file`, `find_files`, `write_file`, and `edit_file` resolve through pinned root directory handles (`O_NOFOLLOW`, device checks, non-blocking FIFO detection). They reject `..`, NUL, symlinks, outside paths, and cross-device links.
- **Protected metadata**: `write_file` and `edit_file` unconditionally reject `.git`, `.hg`, `.svn`, `.jj`, `<workspace_root>/.tars/`, and any in-workspace session store directory under every permission mode—including `full-access`—to prevent hook/config write escapes.
- **Search & file discovery**: `find_files` runs pure-Rust sorted BFS honoring `.gitignore`/`.ignore`; `search_text` runs sandboxed `rg` (supporting literal/regex queries and ignoring VCS directories last so model globs cannot re-include them). Neither follows symlinks.

## Read-before-write and permission modes

Workspace and MCP tool descriptions show the minimum permission mode that can allow a call. This hint stays fixed when you switch modes. Calls still go through the current approval rules, sandbox and path checks.

Overwriting an existing file with `write_file` or editing with `edit_file` requires a prior text `read_file` in the current open instance matching the target's file identity (`device_id`, `inode`, size, mtime, content hash); reopening clears observations. Pre-rename metadata re-checks catch most concurrent external edits, though POSIX leaves an irreducible micro-window between `statat` and `renameat`.

| Mode | Known read-only | Built-in writes | Sandboxed `run_command` | `outside_sandbox: true` | MCP `prompt` | MCP `approve` |
| --- | --- | --- | --- | --- | --- | --- |
| `read-only` | executes | rejects | rejects | rejects | rejects | rejects |
| `ask` (default) | executes | asks | asks | asks | asks | executes |
| `workspace-access` | executes | executes | executes | asks | asks | executes |
| `full-access` | executes | executes | executes | executes | executes | executes |

- `ask` rejects immediately with no confirmation channel on non-TTY CLI / piped stdin.
- MCP `approval = "writes"` treats server-annotated `read_only = true && !destructive` tools as read-only; TARS relies on the server's annotation accuracy.
- Switching modes only affects pending/subsequent decisions; reopening downgrades a live `full-access` mode back to `ask` unless `full-access` was the frozen initial mode.

## Command approval rules

Prefix-based `run_command` rules (`allow` | `ask` | `deny`) load from user-scoped `~/.tars/permissions.toml` (auto-trusted, never auto-modified) and content-hash-trusted `<workspace_root>/.tars/permissions.toml`, plus session-only rules kept strictly in memory. Conservative shell parsing matches single unambiguous commands (`deny` > `ask` > `allow`); pipelines, redirects, subshells, and unknown syntax refuse auto-allow and fall back to permission-mode prompting.

## Command tool and sandboxing

`run_command` executes `/bin/bash -c` inside an OS sandbox—macOS Seatbelt (`sandbox-exec`) or Linux Bubblewrap (`bwrap` + `seccomp-BPF`, requiring unprivileged `userns`). On Windows, `tars-sandbox` designates Microsoft Execution Containers (`mxc-sdk`, `ProcessContainer` / PSEC, requiring Windows 11 24H2 / Server 2025 build 26100+) as the sandbox backend and fails closed when PSEC or native `FileSystemDeny` is unavailable; pinned `ripgrep` `.zip` assets and `search_text` Windows environment forwarding are wired, while `run_command` Windows shell launcher wiring is still pending. Other platforms fail closed without starting processes.

- **Default sandbox scope**: workspace writable; host read-only; private session `TMPDIR`; credential directories/files, shell histories, shell rc profiles, and external session stores denied; `.git/{hooks,config,modules,worktrees}` and the `.git` root entry locked read-only; network off by default (`network = "open"` permits IP + system DNS while still blocking `AF_UNIX`/`AF_VSOCK`). Environment variables are cleared except minimal defaults (`PATH`, `HOME`, `LANG`, `TMPDIR`).
- **`outside_sandbox: true`**: requires a model-supplied justification (never verified by TARS); clears environment secrets, but grants host file and network privileges (`ask` and `workspace-access` prompt prominently; `full-access` runs directly).
- **Known residuals**: Seatbelt lacks a PID namespace so descendants calling `setsid()`/`setpgid()` can leave the tracked process group; only the workspace root's `.git` is locked (nested repos/worktrees are not); secrets outside the blocklist (e.g. `~/.cargo/config.toml`) remain readable under host read-only scope; `SIGKILL` of TARS can orphan running processes.

## Code execution

When enabled, `run_code` executes stateless ES2020 async scripts in QuickJS-NG (`rquickjs` with `std` disabled and zero `unsafe`) without filesystem/network/env globals:

- Scripts may only invoke bound read-only tools (`list_directory`, `read_file`, `search_text`, `find_files`, `recall`) and MCP tools currently classified `KnownReadOnly` (re-verified live on every `tools.call`).
- Write, command, skill, recursive `run_code`, and interactive MCP calls are never exposed. Wall-clock timeouts, `max_subcalls`, memory/stack limits, and turn cancellation interrupt execution immediately—even inside `try { ... } catch {}` or `while (true) {}`.

## Multi-agent narrowing and workspace trust

- **Monotonic narrowing (`child <= parent`)**: `spawn_agent`, `message_agent`, `read_agent`, and `cancel_agent` never grant a child agent tools, permission mode, limits, or MCP servers exceeding its parent. Runtime permission-mode changes and session/workspace command-rule updates take effect immediately across active and reusable child agents while keeping each child clamped to its initial mode ceiling.
- **Two isolated SQLite trust layers**:
  1. `trusted_workspaces` (folder-level path trust via TUI welcome wizard / `tars trust`).
  2. `workspace_trust` (SHA-256 content-pinned trust for `.tars/permissions.toml`, `.tars/agents/*.md`, `.tars/mcp.json`, and `.tars/workspace.toml` on SQLite schema v10).
  Trusting a folder **never** trusts `.tars/` files, and revoking folder trust leaves `workspace_trust` and saved sessions intact.

## Interactive clarification

`ask_user` lets the model request `1..=4` structured choices (or custom input) through `ApprovalsHub`. It is enabled in the TUI, in the interactive CLI without piped stdin and in [ACP sessions](cli.md) when the client advertises `elicitation.form`. Other non-interactive runs omit the tool or fail closed (`NO_CLARIFICATION_ROUTE`).

An ACP form uses `q1` through `q4` for the choices and an optional `qN_custom` text field where allowed. Every question needs an answer. For single choice, send one label or a custom answer. For multiple choice, send an array of distinct labels, custom text or both. TARS rejects the whole form if any answer is invalid.

## Public web search (`web_search`)

`web_search` is a read-only managed client tool backed by `[web_search]` / DeepSeek Search API (`POST /v1/tools/search`, rejecting HTTP redirects). When a session already activates provider-native server search via `[[profiles.<name>.extra_tools]]` or `web_search = true` on `openai-responses`/`anthropic`, `web_search` is omitted so the model never sees duplicate search mechanisms. Note that `web_search` queries leave the host to public search endpoints outside OS filesystem sandboxing (disable with `--no-web-search` or `[web_search] enabled = false`).

## Deferred MCP tool search (`tool_search`)

When attached MCP servers expose large tool catalogs, TARS defers their full JSON parameter schemas behind the read-only built-in `tool_search` tool (keeping built-in workspace and companion tools eagerly bound):

- **Mode & thresholds (`auto` default)**: Defers per agent when its scoped MCP catalog meets `auto_threshold_bytes` (default `16384`), `auto_threshold_tools` (default `16`), or estimated schema tokens ≥ 10% of `context_window`. Child agents evaluate `auto` against their own narrowed MCP scope, so a small-scope subagent keeps its tools eager.
- **Query syntax (search-and-activate)**: `query` supports keyword BM25 ranking (default), exact selection (`select:<name>[,<name>...]`, up to 20 tools), and bounded linear-time regex (`regex:<pattern>`). Matches activate immediately for the next model round of the same turn, recording `BlockContent::ToolChange` in `Context`.
- **Discoverability & cache stability**: `tool_search` uses a static schema without dynamic `enum`s. A delta-only `<deferred-tools>` index in `<system-reminder>` lists deferred tool names grouped by server (budget-bounded with `(+N more)` truncation) without mutating the leading `Role::System` prefix.
- **Shared budget**: Each agent keeps its allowed `pinned_tools` plus up to `max_dynamic_tools` other definitions (default 8, range 1–64) across all deferred servers, including ACP client servers. Eager servers and built-ins are outside this limit. Use `mode = "always"` without eager overrides for predictable counts even with small catalogs. Invoking or explicitly selecting a tool refreshes its recency. A full budget evicts the least recently used dynamic binding. Search results report `evicted` and `skipped_by_budget` when applicable. Search again to reactivate a tool. Reopening restores current bindings in definition order before enforcing the supplied limit. Responses requests using additive tools fall back to the current full tool list after a removal. The limit applies to active definitions, not historical messages or tool results.
- **Security & governance**: Backed by `ReadOnlyManagedTool` (runs in all modes including `read-only` without prompts). Unactivated deferred MCP tools are omitted from the model surface and fail closed (`UnknownTool`) if called directly. Activated tools preserve their `McpToolAdapter` metadata and enforce the same `PermissionMode` and `McpApproval` rules.
- **Isolation, reopen & compaction**: Each child agent owns an independent activation state scoped strictly to its allowed MCP servers. Reopening a session or compacting history restores previously activated MCP tools from `Context` (`ToolChange` state) without SQLite schema changes. `run_code` continues accessing `KnownReadOnly` MCP tools directly regardless of model-facing deferral.

## Turn checkpoints

Committed turns with `write_file` or `edit_file` mutations record pre-write file states in SQLite `checkpoints` for `/diff` and `/rewind`. `run_command` and `!`/`!!` shell side effects are **not** checkpointed (in Git repos `/diff` shows `git diff`; outside Git only tool checkpoints appear).
