# Configuration

CLI and TUI share the same TOML loader. See [config.example.toml](../config.example.toml) and [mcp.example.json](../mcp.example.json) for the full schema and annotated defaults.

## Precedence and path rules

- **Startup immutability**: TARS never auto-creates or silently rewrites `config.toml` at startup; only explicit user actions (such as TUI `/provider`) update it atomically while preserving unrelated profiles and comments.
- **New-session defaults vs. reopen**: TOML (`default_profile` + `[profiles.<name>]`) supplies defaults for new sessions; CLI flags override them field by field; saved sessions freeze `SessionDefinition` on creation and never pick up later `config.toml` edits on reopen.
- **No shell expansion**: Paths in TOML never expand `~` or `$VAR`. Relative `store`, `recovery_dir`, and `workspace_root` in TOML resolve from the directory containing `config.toml`; CLI relative paths resolve from the current working directory. Under `--no-config`, global `config.toml`, `credentials.toml`, `mcp.json`, and user rules/agents/commands are skipped.
- **Safe limits**: Profiles may set per-model limits (`[profiles.<name>.model_limits."<model>"]`, including `max_output_tokens`, `context_window`, `reasoning_efforts`, `default_reasoning_effort`, and `input_modalities` over `["text", "image", "audio", "pdf"]`; omitting `input_modalities` leaves behavior unrestricted) and lower `tool_limits` / `write_limits` / `command` deadlines, never raise built-in hard ceilings. `anthropic` requires explicit `max_output_tokens`; `context_window` is never guessed from model names.
- **Session ID header**: By default, model and compaction requests send the active session or agent ID as `x-session-id` across all providers. Set top-level `session_id_header = "custom-session"` to replace the name, or `session_id_header = ""` to disable it. A whitespace-only value also disables it.

## Isolated credentials store

Model API keys live in a private `0600` `credentials.toml` alongside `config.toml` (or `~/.tars/credentials.toml` / `$TARS_HOME/credentials.toml`), never in `config.toml`, SQLite, or implicit shell environment variables:

- Omitting both `credential` and `api_key_env` defaults to `credential = "<profile>"` (or the provider name on ad-hoc CLI calls); `credential` and `api_key_env` are mutually exclusive.
- Reads/writes fail closed on symlinks, non-regular files, oversized files, or group/world permission bits (`mode & 0o077 != 0`).
- Diagnostics, errors, and exports never echo secret values; for headless CI without `credentials.toml`, opt in via `api_key_env` or `--api-key-env`.

## Session prelude, skills, and custom commands

New sessions prepend a cache-friendly two-region prelude: a static `Role::System` invariant block (plus frozen `system_prompt` / `--system-file`) followed by a dynamic `Role::User` block (`AGENTS.md` / `CLAUDE.md` instructions, `<available_skills>`, `<available_agents>`, `<model_profiles>`, `<env>`), capped at 24 KiB and tightened on small context windows.

- **Cache stability**: Mid-turn or reopened changes to workspace `AGENTS.md`, discovered skills, or permission modes append tail `<system-reminder>` / update blocks rather than mutating the prefix mid-session, folding cleanly back on compaction.
- **Skills**: `load_skill` loads `agentskills.io` packages on demand from `~/.agents/skills`, `~/.tars/skills`, project `.agents/skills`, and project `.tars/skills` in increasing priority. Shared home skills are included by default only with the normal `~/.tars` config directory. Explicit skill directory lists replace the global defaults. Saved sessions keep their resolved paths.
- **Custom commands**: TUI merges built-in `/` commands (highest priority) with user commands (`~/.tars/commands/*.md`) and folder-trusted `<workspace_root>/.tars/commands/*.md`, expanding `$ARGUMENTS` / `$1..$9` / `$$` with zero shell execution.

## Long-session compaction

- **Trigger & opt-in**: Automatic compaction runs only when `context_window` is known and `auto_compact = true` (default). Without `context_window`, only manual `/compact` / `tars session compact` or provider context-window errors compact.
- **Zero-LLM micro-compaction**: Before calling the model for auto-compaction (or opportunistically after idle gaps), stale/superseded tool outputs and stale system reminders inside eligible intervals are folded into artifact stubs in SQLite `history_records` while protecting active work inputs, `load_skill` blocks, and recent images.
- **LLM summary & fallback**: Compaction preserves the fixed prefix and recent tail around protected inputs, storing original blocks in `tars.db` (`recall` inspects archived records on demand). If a frame still exceeds a known `context_window` (or in transient `tars run`), a copy of the frame is trimmed in memory without altering persisted history.

## Code execution

`run_code` (`[code_execution]`) is opt-in and off by default for primary sessions (enabled automatically for read-only `explore` subagents). See [Workspace tools](workspace-tools.md#code-execution) for isolation boundaries.

## Web search

TARS supports two non-overlapping paths for web search:

- **Provider-native search (`extra_tools` / `web_search`)**: Profiles using mixable server-search protocols (`openai-responses`, `anthropic`) can declare raw provider objects under `[[profiles.<name>.extra_tools]]` (for example `{ type = "web_search" }` or `{ type = "web_search_20250305", name = "web_search" }`) or set `web_search = true`. Compaction summary turns automatically clear `extra_tools`.
- **Client `web_search` tool (`[web_search]`)**: When no native server search tool is active on the current session definition and `[web_search].enabled` is not `false`, TARS exposes a read-only `web_search` client tool backed by DeepSeek Search API (`https://api.deepseek.com/v1/tools/search`). Official DeepSeek preset profiles (`https://api.deepseek.com/...`) automatically reuse their stored credential without extra configuration; custom proxy endpoints never auto-forward keys to `api.deepseek.com` unless explicitly configured under `[web_search]`. Set `--no-web-search` or `web_search = false` to disable both native and client search for a session.

## Multi-agent limits

Top-level `[agents]` configures subagent discovery (`dirs`, `include_workspace`) as well as host-level coordinator bounds: `max_depth` (`1..=8`, default `1`), `max_concurrent_per_agent` (`1..=64`, default `4`), `max_concurrent_per_session` (`1..=64`, default `4`), `max_auto_wakeups` (`1..=128`, default `16`), `sibling_debounce_ms` (`0..=5000`, default `50`), and `default_timeout_secs` (`1..=86400`, default `600`). Setting `max_concurrent_per_agent` alone raises `max_concurrent_per_session` to at least the same value.

## External tools

`search_text` runs external `rg` (>= 14) via `[external_tools] rg` (`auto` | `managed` | `system` | `/abs/path`):

- `auto` prefers a SHA-256-verified managed copy under `~/.tars/tools` (failing closed if tampered—never silently falling back to `PATH`), else `rg >= 14` on `PATH` (skipping relative `PATH` entries).
- `rg` is never downloaded silently; only explicit `tars tools install rg` or TUI startup consent fetches the pinned GitHub release over HTTPS and verifies SHA-256 before atomic install.

## MCP servers

Servers live in sibling `mcp.json` (or `TARS_MCP_CONFIG`) and `<workspace_root>/.tars/mcp.json`, selected per profile via `mcp = [...]` (empty by default, max 8 per session, stdio/HTTP only—no SSE):

- **Secret hygiene**: Secret-named `env` vars and `headers` (including `Authorization`) must use `${VAR}` placeholders without default values; `command` accepts no variables; expanded values are never stored in session snapshots, logs, or exports.
- **Workspace `.tars/mcp.json` trust**: Untrusted or modified workspace MCP files never start processes or expand `${VAR}` until confirmed via TUI trust card or CLI `--trust-workspace-mcp`. Definition-level IDs take precedence over workspace IDs.
- **Privilege boundary**: MCP servers run with host user privileges outside TARS's path and sandbox boundaries (see [Workspace tools](workspace-tools.md#read-before-write-and-permission-modes)).
- **Deferred tool search (`[profiles.<name>.tool_search]`)**: Configure `mode = "auto" | "always" | "off"` (default `"auto"`), `auto_threshold_bytes` (default `16384`), and `auto_threshold_tools` (default `16`) per profile; override mode at session creation with `--tool-search auto|always|off`. Per-server `defer: true | false` in `mcp.json` or `.tars/mcp.json` forces deferral (when `mode != "off"`) or keeps that server eager. See [Deferred MCP tool search](workspace-tools.md#deferred-mcp-tool-search-tool_search).
- **Prompt-cache rendering options**: Under default `Fold` rendering, no beta headers are injected across `openai-chat`, `openai-responses`, or `anthropic`, and activations append until eviction changes the active list. Removing tools can invalidate a cached prefix. On endpoints that explicitly support inline tool updates, you can opt in via `[profiles.<name>.render_options]`: `native_tool_changes = true` (Anthropic) or `additional_tools = true` (OpenAI Responses) to keep the top-level `tools` array fixed across additions. Responses falls back to the current full list after a removal.

## Workspace config and unified Agent Profiles

`<workspace_root>/.tars/` stays git-ignored by default (`.tars/.gitignore` contains `*` and existing `.gitignore` files are never overwritten). TARS separates user-global **Model Profiles** from **Agent Profiles**:

- **Model Profiles (user-global)**: Live exclusively in `~/.tars/config.toml` (`[profiles.<name>]`) + `0600` `credentials.toml`. They own `provider`, `model`, `models`, `endpoint`, `credential` / `api_key_env`, and `model_limits`.
- **Workspace selector (`.tars/workspace.toml`)**: Strictly bounded (`#[serde(deny_unknown_fields)]`, 64 KiB cap, handle-relative `O_NOFOLLOW` on both `.tars` and `workspace.toml`). Allows only `schema_version` (`1`), `default_profile`, `include_workspace_skills`, `include_workspace_agents`, `auto_compact`, `compact_threshold`, and `[tool_search]`. Provider connections, endpoints, credentials, inline keys, `permission_mode`, `command.network`, path-based prompt/skill/agent overrides, `hooks`, and unknown keys are rejected fail-closed.
- **Unified Agent Profiles (`.tars/agents/*.md`)**: Reuses the `AgentPreset` Markdown + YAML frontmatter format for both primary and child agents. Existing presets stay compatible; optional `system_prompt_mode` (`append` default | `replace_all` on entry agents only, leaving Rust-side `Governance`/`tars-sandbox`/`.tars/` protections unchanged) and `mcp` (server ID list, never inline endpoints/commands/env) extend behavior. Subagent `spawn_agent` calls still enforce monotonic narrowing (`child <= parent`).
- **Precedence & dual trust gate**: New sessions resolve `CLI flags > trusted .tars/workspace.toml + default_profile (skipping model.profile under --no-config) > global config.toml > defaults`. Reopening saved sessions keeps their frozen `SessionDefinition`. When `default_profile` targets a workspace `.tars/agents/<name>.md`, **both** `workspace_config` (SQLite schema v10) and `workspace_agents` must be content-pinned and unmodified; editing either deactivates it until re-confirmed.

### MCP schema budgets

Each new session resolves individual fields from the selected global model profile
(`[profiles.<name>.tool_search]`), then trusted workspace defaults, then the
selected Agent Profile. Explicit `--tool-search` wins for mode. Saved sessions
retain the resolved policy. ACP clients supply normal MCP servers with stable IDs.

For example, in `.tars/workspace.toml`:

```toml
schema_version = 1
default_profile = "mera"
[tool_search]
mode = "always"
max_dynamic_tools = 8
```

In `.tars/agents/mera.md`:

```yaml
---
name: mera
description: Creative workspace assistant
tool_search:
  pinned_tools: [mcp_mera_canvas__context, mcp_mera_board__read]
---
```

All three layers support `mode`, `max_dynamic_tools` (1–64, default 8) and
`pinned_tools` (up to 16 unique fully qualified MCP names). Omission inherits a
field. A list replaces inherited pins and `[]` clears them. Only available
tools in scope can be pinned. Pins confer no permission. Keep auto thresholds
in the global profile. Child profiles may reduce the dynamic limit or pin count
and tighten deferral. Increasing these limits or weakening deferral is rejected.
See [activation and eviction](workspace-tools.md#deferred-mcp-tool-search-tool_search).
