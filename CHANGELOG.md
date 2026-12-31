# Changelog

All notable changes to TARS will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-rc.3] - 2026-12-31

### Fixed

- Allow Win32k system calls (`UiPolicy { disable: false, clipboard: ClipboardPolicy::None, allow_input_injection: false }`) in Windows MXC `ProcessContainer` launches while keeping all default `BaseProcessUiConfig` / Job Object UI restrictions enabled, fixing the `STATUS_DLL_INIT_FAILED (0xC0000142)` canary probe failure observed on Windows 11 26H2 (`ef7140d`).
- Include the unsigned hexadecimal NTSTATUS representation (for example `-1073741502 / 0xC0000142`) when reporting negative MXC canary probe exit codes (`ef7140d`).

## [0.4.0-rc.2] - 2026-12-31

### Fixed

- Pass `LOCALAPPDATA` (pointing at the private sandbox temp directory) to Windows MXC `ProcessContainer` launches across the canary probe, `run_command`, and `search_text`, fixing the `policy_validation: missing the required variable(s): LOCALAPPDATA` failure observed on Windows 11 26H2 (`4b0fd6a`).
- Add a cross-platform `check_required_env` preflight in `tars-sandbox` matching MXC's case-insensitive `SYSTEMROOT` and `LOCALAPPDATA` contract when `inherit_default_environment` is `false` (`4b0fd6a`).

### Changed

- Decouple the website's displayed version from `Cargo.toml` by resolving the highest stable `vX.Y.Z` git tag (ignoring pre-release tags) and redeploying automatically after a stable `Release` workflow succeeds (`fe08a19`), allowing pre-releases to be cut directly from `main`.

## [0.4.0-rc.1] - 2026-12-31

### Added

- Native Windows (`x86_64-pc-windows-msvc` only) support across core runtime, workspace file tools (safe-Rust reparse-point and junction guards), config persistence, CLI/TUI, and `windows-latest` CI (#5).
- Microsoft Execution Containers (`mxc-sdk` `ProcessContainer` / PSEC, Windows 11 24H2 / Server 2025 build 26100+) as the Windows sandbox backend in `tars-sandbox`, failing closed where PSEC or native `FileSystemDeny` is unavailable (#5). Note: `mxc-sdk` documentation states four "Required" telemetry events are collected on eligible Windows builds regardless of `enabled: Some(false)`, consent, or policy.
- Pinned Windows `x86_64` `ripgrep` 15.2.0 `.zip` assets, safe `.zip` extraction, `search_text` Windows environment forwarding, and PowerShell `run_command` launcher wiring (`pwsh.exe` → `powershell.exe` with MXC `MergedPipes`) (#5).
- Windows `x86_64-pc-windows-msvc` `.zip` release packaging, `install.ps1` PowerShell installer (`[Environment]::SetEnvironmentVariable` user `Path` update, `-NoModifyPath` / `TARS_NO_MODIFY_PATH=1`), and `.zip` support in `tars update` (#5). Windows binaries are not yet Authenticode signed.
- Bounded PNG result negotiation for client HTTP MCP servers in ACP/MCP (#5).
- Pre-release workflow hardening in `.github/workflows/release.yml` (strict SemVer 2.0.0 validation, pre-build non-empty changelog check, `--verify-tag`, `--prerelease --latest=false`, and explicit opt-in install commands in release notes) plus `docs/releasing.md`.

### Fixed

- Preserved required MCP environment variables and handled `PATHEXT` lookup in `tars doctor` on Windows (#5).
- Eliminated a race in the TUI `workspace_rules` test by capturing the reconciled `ToolProgressSnapshot` from `Message::Finished` before async `Message::Materials` retires live calls (#5).

### Known limitations (pre-release)

- End-to-end execution of `install.ps1` and TUI launch were observed on Windows 11 26H2 in `v0.4.0-rc.1`; full live MXC `ProcessContainer` execution, PowerShell `run_command`, `search_text` / `rg.exe`, and Windows-hosted `tars update` remain to be verified once `v0.4.0-rc.2` is tested.

## [0.3.9] - 2026-12-30

### Added

- Configure deferred MCP tools in model profiles, trusted workspace settings and Agent Profiles. Use `pinned_tools` for fully qualified tool names and `max_dynamic_tools` for the shared dynamic limit. Agent settings take precedence over workspace and model defaults.
- Workspace and MCP tool descriptions now tell the model the minimum permission mode for a call. Existing approval and sandbox rules still apply.

### Changed

- Each agent now keeps up to eight dynamic MCP tool definitions by default across all deferred servers. Pinned and eager tools are outside this limit. Search again to reactivate an evicted tool.
- The website now reads its displayed version from the workspace manifest (#4).

## [0.3.8] - 2026-12-29

### Changed

- Model and compaction requests now send the active session or agent ID in `x-session-id` by default across providers. Set `session_id_header = ""` to opt out or supply a custom header name.

- ACP clients receive a stable model error category when a model call fails. Raw provider error details stay out of the editor timeline.

### Fixed

- Live ACP permission requests now include the full MCP arguments so reviewers can inspect the proposed operation.
- Manual session compaction honors custom session header names and explicit opt-outs.

## [0.3.7] - 2026-12-28

### Added

- Per-model `input_modalities` (`text`, `image`, `audio`, `pdf`) configuration under `[profiles.<name>.model_limits."<model>"]` with validation, TOML round-trip preservation, CLI/ACP preflight enforcement, and ACP exposure (`_meta["tars.dev/inputModalities"]` on model options and `inputModalities` in `_tars/session/runtime`).
- On-demand deferred MCP tool search (`tool_search` built-in tool with BM25, `select:`, and linear-time `regex:` lookup, `ToolSearchMode`, per-server `defer`, and per-agent activation state restored across reopen and compaction).

### Fixed

- Upgraded `rquickjs` from `0.14.0` to `0.15.0` to remediate `RUSTSEC-2026-0709` (QuickJS-ng use-after-free bugs in `run_code` sandbox).

## [0.3.6] - 2026-12-21

### Added

- Top-level `session_id_header` config option (on `causa 0.4.1`) to send the active session/agent ID header on model and compaction requests across all protocols.
- Workspace config (`.tars/workspace.toml`) and Agent Profile extensions (`system_prompt_mode`, `mcp`) with dual trust gate across CLI, TUI, and ACP.
- Negotiated ACP child-agent lifecycle events and cancellation RPC.

## [0.3.5] - 2026-12-20

### Added

- **Editor integration via `tars acp` preview (`30762a6`, `5e544de`, `7871163`)**: Added the `tars acp` subcommand (using `agent-client-protocol = "5.9"`) serving persistent Agent Client Protocol v1 editor sessions over newline-delimited JSON-RPC on stdio, including shell completion entries, multi-session hosting per connection, streaming text/reasoning/tool status updates, permission approval via `session/request_permission`, `session/set_mode`, workspace session listing (`session/list`), renaming (`session/set_title`), reopening (`session/load` with history replay and `session/resume` without replay), graceful cancel-and-save on `session/close` and stdin EOF (bounded to 15 seconds), and permanent deletion of inactive workspace sessions (`session/delete`).
- **Session-local editor MCP servers (`3f406b5`, `af6aed1`)**: Added opt-in flags `--allow-client-mcp` (unsandboxed local stdio MCP servers with absolute executable paths) and `--allow-client-http-mcp` (Streamable HTTP MCP endpoints without URL credentials/queries/fragments, rejecting SSE and duplicate/transport-managed headers), keeping literal args, env vars, and headers out of saved session definitions and masking echoed values of at least 4 bytes.
- **ACP `ask_user` elicitation, model switching, context usage, & slash commands (`c0f9a56`, `14de9f7`, `e594a61`)**: Routed `ask_user` through negotiated `elicitation/create` forms when the client advertises `elicitation.form`; added idle `model` and `thought_level` configuration selectors via `session/set_config_option` persisted on the session definition; reported `usage_update` token estimates, live compaction status (`session.compaction`), and notices (`session.notices`); and exposed custom Markdown slash commands from user/trusted workspace command directories (`$1`–`$9` and `$ARGUMENTS` expansion).
- **ACP tool cards, file diffs, runtime snapshots, & background activity (`fd788db`, `47f81d5`, `7362080`)**: Emitted bounded committed tool results (omitting shortened/spilled/>16 KiB `rawOutput` and matching `rawInput` only when complete) and native diffs (new files up to 16 KiB and existing files from approval previews) after turns settle and save; added negotiated read-only `_tars/session/runtime` snapshots (`tars.dev/sessionRuntime = 1`, capped at 128 entries) and `_tars/session/activity` background task count notifications (`tars.dev/sessionActivity = 1`, sampled every 500 ms).

### Changed

- **TUI episode folding & minute-scale elapsed durations (`20bfd57`)**: Folded rail-free `Edit`/`Write` calls (succeeded and rejected, excluding failed/cancelled/timed-out/unknown outcomes and calls with permission rule summaries or inline diffs) into one summary line per episode with deduplicated succeeded file counts (`◆ Edited N file(s), M rejected` / `✗ Edit  M files · rejected`), merged non-`Edit`/`Write` foldable activity across interleaved edits into one `◆ Explored ...` line in both live and persisted transcripts (`TranscriptSegment::EditSummary`), and formatted elapsed durations ≥ 60s as `Xm Ys` / `Xh Ym` in `Worked for ...` dividers and the activity bar.

### Fixed

- **MCP preview & spawn fingerprint consistency (`b018f4d`)**: Preserved MCP approval previews and spawn fingerprints consistently across JSON feature sets.
- **SQLite concurrent WAL initialization retry (`ec6081f`)**: Retried busy WAL initialization in `tars-store-sqlite` during concurrent first opens.
- **`ask_user` display-label collision rejection (`57dd1f3`)**: Rejected `ask_user` option labels that collide after display escaping.
- **ACP session-not-found, `max_tokens` suffix, & tool ID/approval clarity (`5f9438f`, `db78f00`, `5f186c3`)**: Returned the ACP session-not-found error with the requested session ID, delivered the missing trailing text suffix on `max_tokens` stops (omitted from saved history), aligned live tool block IDs with history replay (including turn ID disambiguation on concurrent reuse), and clarified approval scope wording.

## [0.3.4] - 2026-12-17

### Added

- **Native & client `web_search` support on `causa 0.4` (`c21005e`, `b885830`)**: Upgraded `causa` to `0.4.0`, added `extra_tools` / `web_search` configuration (`[[profiles.<name>.extra_tools]]`, `[web_search]`, `--web-search` / `--no-web-search`, `--extra-tools`), implemented the read-only client `web_search` tool backed by the DeepSeek Search API (`POST /v1/tools/search`, refusing redirects and reusing official DeepSeek preset keys while deduplicating against active provider-native search), streamed `ServerToolDelta` and `citations` across CLI/TUI, and added the `/web_search` command and configuration panel.
- **Source-grouped `/skills` browser, `$skill` completion, & session skill controls (`cf391b5`, `b885830`)**: Added `SkillEntry.source_root`, global `~/.agents/skills` discovery under the default `~/.tars` config directory, `ManagedSession::{set_skill_source, set_skill_enabled, skill_catalog, loaded_skill_digests}` with persisted `disabled_skills`, `/skills` grouped picker with `Ctrl+P`/`N`/`A`/`E` navigation, detail view, `[draft]`/`[loaded]`/`[version differs]`/`[off]` markers, `Ctrl+T` session toggling, `/skills add|remove <dir>`, and `$` inline skill completion.
- **Bottom-anchored TUI drawer pickers, `@image` attachment, & provider defaults (`b885830`)**: Replaced full-screen/top command overlays with 140 ms bottom-anchored slide drawers (`Drawer`, `ChoiceMenu` for `/settings` and `/export`, `/effort` picker, category-grouped `/` menu, and workspace recent session hint on landing), added `Enter`-to-attach / `Tab`-to-reference for `@image` candidates, extended `Ctrl-V`/`Alt-V` text clipboard paste across panels and input modals, and auto-prefilled Anthropic `max_output_tokens` (`8192`) and discovered `context_window` in `/provider` Step 4.
- **Anchored request token estimate in `/context` (`05e9558`)**: Added `ContextBreakdown::estimate_tokens` calibrated against the session's persisted `snapshot_anchor()` so the TUI `/context` window bar matches compaction's anchored token estimate while labeling the category table as an explicit byte-share breakdown.

### Changed

- **5-ring DDD boundary cleanup & `tars-app` facade removal (`e181341`, `090a439`, `1fe94b6`, `97fb198`)**: Removed vestigial synchronous subagent execution types (`OperationExecutionMode`, `SpawnAgentOutcome`, `AdmittedOutcome::WaitSync`) so `CollaborationBackend` returns `OperationReceipt` directly; deleted all 17 `tars-app` Strangler-Fig re-export facades and relocated `ToolSource` (`tars-config::tool_source`) and `tars update` HTTP transport (`tars-tools::release_download`) to Ring 2; split `HistoryArchiveRepository` into `ArtifactArchiveReader` and `CompactionHistoryStore` while unifying `CoordinatorSettings` and `StoredCheckpoint`; extracted `ResolvedCliConfig` across CLI subcommands; and replaced handwritten TUI clipboard Base64 helpers with the `base64` crate.
- **Unified material/repair contracts, session-shared `MediaVault`, & single persistence queue (`34e2295`, `1b0741b`)**: Upgraded `MaterialVersion` to bind `(SessionTarget, agent_id, generation)` across root and child agents, shared one content-addressed `MediaVault` per open session across `AgentUnit`s via per-agent `MediaVaultResolver::with_archive`, isolated legacy v2.4 records behind `tars_store_sqlite::legacy` in favor of single-pass `StoredSessionSnapshot` SQLite serialization, and consolidated root snapshots, wakeup admissions, and child/shell outbox commits onto one FIFO `persistence_queue` on `Entry::State`.
- **Test pyramid pruning & scoped CI benchmark gate (`4773e55`–`9fb6c54`, `5cc8ded`–`357c651`)**: Relocated 136 pure domain unit tests from `tars-app` to `tars-execution` (`TurnEngine`) and `tars-context` (`InMemoryCompactionStore` compaction/recall suites) plus `HistoryStore` tests to `tars-store-sqlite` (raising Ring 0–1 domain test share from `11.0%` to `20.6%`), shared MCP stdio and local HTTPS fixtures across crates, deduplicated cross-ring permission/sandbox matrices and moved CLI parser/completion checks to unit tests (`tars-cli` integration subprocess spawns `319 -> 157`, `-50.8%`), folded sequential SQLite DDL migration tests into `schema_migration_tests.rs` (`-89.6%` inline DDL) while trimming non-wire `3×` protocol loops and fixed sleeps above `500 ms`, and wired offline `benchmark/tests` into `.github/scripts/scoped-test.py` and `.github/workflows/ci.yml`.

### Fixed

- **TUI hardware cursor anchoring for CJK IME input (`2ca0a93`)**: Positioned the native terminal cursor directly on the active caret cell across the main composer, empty placeholder, slash-command query, `/find` bar, and `Ctrl-R` history search bar (removing the reversed-cell software caret) and wrapped long CJK runs with `WordOrGlyph` so IME preedit text and candidate windows anchor accurately.
- **Repair HTTP test wire ID assertion (`e9296b4`)**: Updated `repair_real_three_protocols_cancel_adopt_or_reopen_remove_save_and_continue` to match the recorded `provider_call_id` from per-fixture `workspace_http` IDs.
- **`wait_saved` writer-gate barrier**: Ensured `ManagedSession::wait_saved` waits for `writer_gate` release and deferred root-snapshot `entry.changed()` notifications until after `_writer_guard` drops so immediate `SessionHost::fork` calls never race a finishing background save.

## [0.3.3] - 2026-12-14

### Added

- **Multi-agent coordinator limits in `[agents]` (`c8bd690`)**: Exposed `max_depth`, `max_concurrent_per_agent`, `max_concurrent_per_session`, `max_auto_wakeups`, `sibling_debounce_ms`, and `default_timeout_secs` under `[agents]` in `config.toml` and `config.example.toml` with CLI overrides.
- **Per-round stop reason & token usage telemetry (`9288cd5`)**: Published `ProgressUpdate::RoundCompleted(RoundTelemetry)` with `stop_reason`, `raw_stop_reason`, and per-round `usage` across execution progress streams and headless CLI output.

### Changed

- **On-demand session working-set recovery & incremental indexes (`7452518`–`552741c`)**: Deferred terminal operation results, operation relationships, checkpoint details, rewind checkpoint pages, archived session images, and verified idle child history/media on reopen; added SQLite `operation_totals` / `operation_delta`, `archive_refs`, `verified_media`, and `plain_agents` summary caches while keeping verified cold idle children in `Slot::Stored` instead of retaining decoded contexts in RAM (`200k_tokens` resume Wall `28.35 -> 20.32 ms`, Peak RSS `27.03 -> 25.41 MiB`; `+0.125 MiB` idle RSS across 24 complex idle children).
- **Session-shared `McpRuntime` for child agents (`0041495`)**: Shared one session `McpRuntime` across child agents via scoped non-owning views and released `SingleWork` workspace and MCP handles on settlement instead of spawning duplicate stdio MCP servers per child.
- **Startup probe overlap & faster session fingerprints (`23add5d`, `5268ff4`, `36dd368`, `e00df41`)**: Warmed lazy sandbox and `rg` probes concurrently while awaiting the model, reused startup sandbox probes across the session host (`tools-on` `t_first_request` p50 `7.36 -> 6.75 ms`), reused fingerprint byte counts for root session saves, and updated `sha2` to `0.11`.

### Fixed

- **Lock-free external media verification (`35ae2bc`, `552741c`)**: Verified spilled external artifacts and loaded child material media outside `Entry::state` and `SessionCoordinator::state` mutex locks, and bounded blob snapshotting behind `io_semaphore` so `/copy` and status queries do not stall behind I/O.
- **SQLite replacement trigger invalidation (`a7d9a89`)**: Added `BEFORE INSERT` / `BEFORE UPDATE` row-conflict invalidation triggers on `operations` so SQLite `REPLACE` overwrites cleanly invalidate `operation_totals` and `operation_delta`.
- **Retry reconciliation & child permission inheritance (`8c64ddf`, `19d98f5`)**: Reconciled session saves and multi-agent outbox delivery across retries, and derived child permission hubs directly from the live root hub.

## [0.3.2] - 2026-12-10

### Added

- **Website & brand identity**: Hosted `install.sh` on `tars.inceptae.com` (`ad85af6`) and added the TARS horizon brand identity, icon kit, and README banners (`614736f`, `2f2667f`, `5baa0d7`).

### Changed

- **Deferred sandbox probe & external tool resolution on startup (`eed42c7`)**: Added `LazySandbox` with zero-spawn `preflight()` checks, replaced external `cat`/`grep`/`head` in sandbox probes with POSIX shell builtins, and added `ExternalTools::deferred`, reducing `tools-on` cold-start `t_first_request` p50 from `53.28 ms` to `7.52 ms` (`-85.9%`).
- **SQL-backed session selector resolution & summary listing (`451902d`)**: Added `SessionStore::resolve_selector` (exact PK lookup, early-stop `latest`, escaped `LIKE` prefix) and JSON1-backed `list_summaries`, making `--resume` `O(1)` across multi-session SQLite stores (`17.63 -> 8.68 ms`, RSS `20.59 -> 16.75 MiB` at 200 sessions).
- **Lower long-session memory amplification (`a1ffb3f`)**: Added zero-DOM fast path in `tars_context::material::vocabulary::decode`, `SessionStore::list_child_agents`, zero-clone `opening::initialize` / `read_saved_history`, and streaming SHA-256 `RecordFingerprint` in `WriterState` (`snapshot_clones == 0`), cutting 200K-token `--resume` RSS scaling delta by `24.0%` and `session history --json` Peak RSS by `27.4%`.

### Fixed

- **Multi-agent wakeup & debounce latency (`563a626`, `f3c9178`)**: Dropped the idle `Notify::notified()` waiter before entering `sibling_debounce` (eliminating the 50 ms bimodal wakeup tail on final sibling completion) and closed a transient completion/wakeup race in `supervisor`.
- **Blocking worker progress delivery (`2cb06f7`)**: Emitted returned progress after a blocking worker completes.

## [0.3.1] - 2026-12-09

### Added

- **Self-upgrade CLI (`tars update`)**: Added `tars update [--yes]` (with `bash`/`zsh`/`fish` shell completions) to resolve the latest release redirect from `Pref2rence/tars`, verify `SHA256SUMS.txt` and archive SHA-256 over allowlisted HTTPS hosts, safely extract the platform binary with `--version` preflight and live TTY download progress, atomically replace the executable via `rename(2)`, and prompt to restart active sessions (`5e4d45f`).
- **Website & design system**: Added the static documentation and benchmark site in `website/` with automated Cloudflare Workers deployment (`541c57c`, `d38e34a`, `123760f`).

### Changed

- **Pure DDD 5-ring 13-crate workspace topology**: Split `tars-core` into `tars-kernel`, domain crates (`tars-catalog`, `tars-governance`, `tars-execution`, `tars-context`), infrastructure adapters (`tars-sandbox`, `tars-config`, `tars-tools`, `tars-store-sqlite`, `tars-extensions`), `tars-app`, and interface crates (`tars-tui`, `tars-cli`), enforced by `.github/scripts/check-workspace.py` and `.github/scripts/scoped-test.py` (`2acfdf1`–`b7c8d7d`, `8f8109f`, `abf8257`).
- **Dependencies**: Updated `serde_json` to `1.0.157` (`7fc89d3`) to resolve `RUSTSEC-2026-0649`, `RUSTSEC-2026-0650`, and `RUSTSEC-2026-0659`.

### Fixed

- **Calibrated prompt usage anchor persistence (`#2`)**: Persisted paired `{ prompt_tokens, prepared_bytes }` in `WireSessionUsage.prompt_anchor` across session save, reopen, and offline `inspect`, resetting stale anchors on rewind and cross-model switches (`51bc01d`).
- **MCP test stability**: Widened startup timeout in slow and relist tests under parallel load (`5da7de0`).

## [0.3.0] - 2026-12-05

### Added

- **Working Episodes, live intermediate-commentary splitting, and folded activity trails**: Unspoken thinking + tool rounds group into coherent Working Episodes (`◇ Thought for X.Xs, ~N tokens` / `◇ Thinking…` at top, indented tools folded across rounds into `◆ Explored ...` / `◆ Searched ...` / `◆ Ran ... commands`, and `─ Worked for X.Xs ─` before replies); intermediate explanatory text archives prior live episodes mid-turn without waiting for turn end while discarding aborted same-invocation stream retries.
- **Sticky user prompt pin with `Done` / `interrupted` status badge**: Scrolled active/historical `UserTurn` blocks pin as a 3-row `surface` header (`› <prompt>`) with a click-to-jump target, displaying right-aligned `Done` (once finished with a final reply) or `interrupted` (when interrupted/cancelled/unpaired), omitted while a turn is actively running.
- **Unified runtime `<system-reminder>` pipeline & workspace raster image reads**: Added unified `<system-reminder>` injection and folded muted display across turns (`e06c22d`), plus bounded workspace raster image inspection in `read_file` (`8d4303f`).
- **Per-model thinking efforts, `max_output_tokens`, SQLite effort memory, and `-p --effort`**: Added per-model `enabled_reasoning_efforts`, `default_reasoning_effort`, and `max_output_tokens` in Step 4 of `/provider`, SQLite `model_reasoning_preferences` persistence, and `-p --effort` CLI support (`362137d`, `4024c72`, `eadaf8e`).
- **TUI visual & interaction ergonomics**: Quiet centered borderless transcript blocks with folded/timed thinking history (`6c8f2fe`, `854a4f1`), mouse drag-selection copy via OSC 52 and native clipboard (`854a4f1`), compact header/footer chrome with content-area notices (retiring `"Input accepted; Ctrl-C cancels this work"` from the bottom chrome bar), swapped `!` (local/silent) vs `!!` (attach-next-turn) workspace shell modes (`4a7d5e2`), and `workspace-access` permission mode (replacing `accept-edits` with serde/CLI aliases and narrowing `Shift-Tab` to `ask` ↔ `workspace-access`).

### Changed

- **Non-blocking `Preparing <tool>` & `Running <tool>` ownership in bottom activity bar**: Streaming `ToolCallDelta` drafts (`⠋ Preparing ...`) and active `Waiting` / `Running` tool executions render solely in the fixed bottom activity bar (or inline approval cards) rather than duplicating rows or causing pop-in/pop-out churn inside Working Episodes; finished `run_command` (`Bash`) calls count directly into `commands`.
- **Async-only subagents, clearer child attribution, and repair guidance**: Made `spawn_agent` / `message_agent` async-only with the reusable `general` preset (`325fee9`), numbered concurrent child agents (`[explore #1]`, `[explore #2]`), raised default timeouts (`ca244f4`), and clarified interrupted-material repair prompts (`c8ae557`).
- **Docs & CI**: Redesigned `README.md` with CLI reference and benchmark charts (`f2c7a08`), updated `install.sh` upstream URL (`957dd62`), and tuned GitHub Actions workflows with Node 24 actions, Rust caching, concurrency, and workspace non-dev checks (`23486aa`, `379eda5`, `1a02953`).

### Fixed

- **UTF-8 multi-byte streaming safety & blank-gap stability**: Fixed char-boundary clamping past `MAX_REFLOW_TAIL` in `Preview::wrap_incremental` when streaming long CJK text without blank lines, suppressed phantom `Streaming…` banners while body text is empty/whitespace, eliminated blank gaps above child agent progress (`a1e093a`), and retired stale `Tool observations incomplete` warnings once committed materials settle while preserving `tools.corrected` (`efcf017`, `c4ad490`).
- **TUI theme & layout polish**: Fixed inline code contrast, dark surface ink, `COLORFGBG` fallback (`e248823`), streaming Markdown block alignment, and paused human-approval tool timers (`cd0711b`).

## [0.2.1] - 2026-12-01

### Added

- **Explicit per-model `max_tokens` and `context_window` (`[profiles.<name>.model_limits."<model_id>"]`)**: Added per-model limit persistence in `config.toml` (`ModelProfile` forwarding to sub-agents as well), `/provider` Step 4 (`ConfigureModels`) configuring `max_tokens` and `context_window` per selected model, and CUA TUI wizard fixes (re-editing configured presets/profiles without losing hidden fields and reloading `/new` via `config_generation`).
- **`--no-agents` CLI flag**: Added `--no-agents` across `tars -p`, `tars run`, and `tars session create` to explicitly disable sub-agent collaboration (`<available_agents>` and `spawn_agent`).
- **Default unlimited rounds & tool calls, workspace-internal absolute path normalization, and enriched tool guidance**: Changed `SessionDefinition::max_model_rounds` and `max_tool_calls` to `Option<u32>` (default `None` mapped to `u32::MAX` for unlimited execution while keeping explicit integer overrides), normalized canonical workspace-internal absolute paths across workspace tools while still rejecting escapes/symlinks, raised `read_file` default `max_lines` to `1000`, and enriched `read-before-write` diagnostics with file byte/line hints and `run_command` timeout guidance.
- **Read-only PTC (`run_code`) internal read decoupling & built-in `explore` scoping**: Decoupled internal `run_code` `read_file` budgets from LLM context truncation while preserving strict read-only execution and final `CodeExecutionSettings::max_output_bytes` capping, and auto-enabled default `CodeExecutionSettings` for built-in strictly read-only `explore` sub-agents.
- **Persistent in-session model/profile switching (`SCHEMA_VERSION = 7`, `RuntimeModelSlot`, `ManagedSession::switch_model`, `/model`)**: Added `SessionModelOverride` (`ModelSwitchTarget` / `ModelSwitchOutcome`), SQLite schema v7 (`sessions.model_override_json` with idempotent `v1..v6 -> v7` migration, pre-v7 read-only compatibility, fork preservation, and zero plaintext credentials), dynamic `RuntimeModelSlot` and `CompactionRuntime::update_model_config` updates, cross-`(provider, model)` `ContentPart::Sealed` stripping, `reasoning_effort_override` / single-turn `UsageTracker` reset (preserving cumulative `UsageHub`), and `tars session {list, show}` active-model reporting while keeping the initial `SessionDefinition` immutable. In the TUI, `/model [profile | profile:model | model]` and `Panel::Models` now switch an idle open session in place (updating per-entry `[active]` markers, header, welcome, `/status`, `/context`, `/effort`, and `/new` / `/clear` inheritance, refusing active turns cleanly, and falling back to opening a new session when none is open).
- **Rounded wireframe TUI composer (`BorderType::Rounded` + `Borders::ALL`)**: Updated the main composer frame from horizontal top/bottom separators to a four-sided rounded wireframe box (`╭─╮│╰─╯`) with symmetric inner padding (`│ ❯ … │` / `│ ! … │`), synced line-wrap width calculation (`width - 10`), preserved `muted` / `accent` / `warn` state border colors, and clean `30×12` / popup alignment.
- **Adaptive TUI color themes (`[tui] theme`, OSC 11 auto-detection, and `/theme`)**: Added `[tui] theme = "auto" | "dark" | "light" | "high-contrast"` (`TuiTheme`) in `config.toml`, startup OSC 11 terminal background polarity probing (`probe_terminal_dark` / `parse_osc11_luminance`, falling back to `dark`), semantic theme tokens (`Theme::{dark, light, high_contrast}`) threaded across surfaces, Markdown, syntax highlighting, and `/find`, and in-memory `/theme` switching with `Tab` completion.
- **TUI prompt/chrome ergonomics, cross-session SQLite prompt history (`Ctrl-R`), `?` shortcuts, and inline child progress**: Added SQLite schema v4 `prompt_history` (`MAX_PROMPT_HISTORY_ENTRIES = 2_000`, `16 KiB`/entry) powering `↑`/`↓` stepping and `Ctrl-R` incremental reverse search (`Ctrl-S` workspace filter, `Enter` select, `Esc` restore), empty-draft `?` keyboard shortcuts modal, active model in the compact header, context-aware footer hints (`Esc interrupt` only when active, `Ctrl-P` vs `/` hints, `Idle · Saved` status), complete `Tab` completion across slash command arguments, and an inline child-agent progress strip (`├─`/`└─ [name] ⠋ status (elapsed)`) at the root transcript tail.
- **TUI `!` / `!!` workspace shell mode, `Ctrl-B` background handoff, and `BackgroundShellRegistry`**: Added `! <cmd>` (sandboxed workspace execution rendering a transcript card and prepending output context to the next turn without triggering a spurious LLM turn) and `!! <cmd>` (silent/local-only; `Backspace` on empty or `Esc` exits shell mode), `Ctrl-B` foreground-to-background handoff for active `run_command` or `!`/`!!` commands, `run_command(background: true)`, and companion `KnownReadOnly` built-in tools `read_command_output` and `stop_command` backed by `BackgroundShellRegistry` (`MAX_BACKGROUND_SHELLS = 8`, `256 KiB` ring buffer, daemon watcher lifecycle settled on session close and `cancel_all_active()`).
- **Turn-scoped file checkpoints, `/diff`, `/rewind`, and `tars session rewind`**: Added SQLite schema v5 (`checkpoints`, `checkpoint_files`, `checkpoint_blobs`) capturing earliest per-turn pre-write snapshots for `write_file` and `edit_file` (explicitly excluding `run_command` side effects), `ManagedSession::workspace_diff` and TUI `/diff` (bounded `git diff` + untracked files in Git worktrees, or synthesized checkpoint diffs outside Git), and `ManagedSession::rewind` / TUI `/rewind` / CLI `tars session rewind` (`--list`, `--checkpoint`, `--turn`, `--mode conversation|files|both`, `--force`, `--json`) with `sha256` external-edit conflict detection and compaction-boundary validation.
- **Interactive `/mcp` panel, `tars mcp` CLI, and trust-gated workspace `.tars/mcp.json`**: Added SQLite schema v6 (`SCHEMA_VERSION = 6`) extending `workspace_trust` with `kind = 'workspace_mcp'`, `tars mcp {list, add, remove, test}` CLI subcommands (with shell completions) and `tars_core::config::mcp_manage` enforcing `${VAR}` placeholder hygiene, TUI `/mcp` panel (`Enter` inspect ready/skipped tools & config, `r` reconnect, `Space` session-only enable/disable without mutating `SessionDefinition` or `mcp.json`, `a` add-server form), and trust-gated `<workspace_root>/.tars/mcp.json` (TUI inline trust card and CLI `--trust-workspace-mcp` on `session create`, `session run`, and `tars -p --resume`).
- **Interactive `ask_user` clarification tool (`BuiltinTool::ALL` = 13)**: Added `BuiltinTool::AskUser` (`"ask_user"`, `ToolPermissionClass::KnownReadOnly`, `1..=4` questions, `2..=6` options, single/multi-select, optional `allow_custom`, `work_timeout_secs` timeout class) routed through `ApprovalsHub` to a bottom-anchored inline TUI clarification card (`500 ms` accidental-key guard, `30×19` size check, `[agent: <name>]` child prefix, scoped `Esc`/`Ctrl-C` cancelling only the clarification request) and interactive CLI TTY prompts (`should_connect_stdio`), omitting/failing closed immediately (`Rejected`, `NO_CLARIFICATION_ROUTE`) on non-TTY, piped, and `tars -p` invocations.
- **`/context` breakdown, footer high-water warnings, and explicit window configuration**: Added `/models` metadata extraction (`context_length`, `max_context_tokens`, `input_token_limit`, `top_provider.context_length`), `ContextBreakdown`, `ManagedSession::context_breakdown`, `UsageTracker::last_prompt_tokens`, TUI `/context` (bar chart + 8-category breakdown), and footer `WARN` (`>= 80%`) / `ERR` (`>= 95%`) coloring; replaced implicit window-size heuristics with explicit per-model limits.
- **Cross-agent repository conventions (`CLAUDE.md`, subdirectory `AGENTS.md`, `.agents/skills`)**: `DynamicSection::WorkspaceInstructions` falls back to `<workspace_root>/CLAUDE.md` only when `<workspace_root>/AGENTS.md` is missing (`NotFound`); `SubdirInstructionsProcessor` discovers `AGENTS.md` / `CLAUDE.md` in intermediate ancestor subdirectories touched by successful `read_file`, `write_file`, or `edit_file` calls (symlink-safe via `fs::canonicalize`, capped at 16 directories per session, injected on the next submit and reconstructed on reopen); and `SkillDiscovery` scans `<workspace_root>/.agents/skills` before `<workspace_root>/.tars/skills` with canonical root deduplication.
- **Custom Markdown slash commands (`tars_core::commands`) and `/skill:<name>`**: Added Markdown slash command discovery from `<config_dir>/commands/` and folder-trusted `<workspace_root>/.tars/commands/` (including one-level `<ns>/<name>.md` as `<ns>:<name>`, `64 KiB` file cap, `128`-command limit, `fs::canonicalize` containment, optional YAML `description` / `argument-hint`, built-in command precedence, and pure-text `$ARGUMENTS` / `$1..$9` / `$$` expansion via `expand_command_template` with zero shell execution), `ManagedSession::available_skills`, and TUI completion/dispatch for custom commands and `/skill:<name>`.
- **SQLite schema v3, runtime `/effort`, and `/thinking` preview toggle**: Migrated `<store>/tars.db` to `SCHEMA_VERSION = 3` adding `sessions.reasoning_effort` (with automatic v1/v2→v3 migration, read-only v1/v2 compatibility, and fork preservation), added `ManagedSession::{reasoning_effort, set_reasoning_effort}` and `DefinitionError::InvalidReasoningEffort`, added TUI `/effort [off|low|medium|high|xhigh|default]` (`Tab` completion, footer `effort:<val>` badge, `/status` reporting), and added `/thinking [on|off]` to toggle uncapped full streaming reasoning expansion.
- **TUI collapsible large-paste chips (`[Pasted text #N ...]`)**: Multiline pastes reaching `>= 6` lines or `>= 400` Unicode characters (when not consumed as local image paths) collapse into `[Pasted text #N ...]` chips in `PasteStore`, supporting atomic `Backspace`/`Delete` removal and single-pass lossless expansion across submit, `/queue`, and `$EDITOR` (`Ctrl-G`/`/edit`).
- **TUI `Ctrl-V` / `Alt-V` clipboard binary image paste**: Added asynchronous system clipboard raster image reading on macOS (`osascript` JXA `AppKit`) and Linux (`wl-paste` / `xclip`) with a 3-second timeout and `5 MiB` / 8-image bounds, attaching images directly to `pending_images`.
- **TUI desktop terminal notifications (`OSC 9` / `OSC 777` / `BEL`) and `/notify`**: Added `NotificationMode` (`auto` / `osc9` / `osc777` / `bel` / `off`, `TARS_NOTIFY=0` opt-out, `$TMUX` DCS passthrough, control-character sanitization) triggering on approval/trust cards and `>= 5s` non-cancelled turn completions, with `/notify` runtime configuration and `Tab` completion.

### Changed

- **Session-shared sandbox & parallel Seatbelt probing**: Shared `Arc<Sandbox>` across a session (`2adc5e9`) and parallelized independent Seatbelt probes to cut `tools-on` cold startup overhead, and suppressed redundant stderr sandbox status lines on brief `tars run` / `tars session run` invocations when all capability dimensions are `full`.
- **Atomic subagent concurrency reservation & sharper built-in delegation prompts**: Fixed concurrent `spawn_agent` batch limit TOCTOU races via RAII `ConcurrencyReservationGuard`, aligned `DEFAULT_MAX_ACTIVE_OPS_PER_AGENT` to `4`, and refined `general` / `explore` role prompts to curb redundant coordinator re-reads and polling loops.
- **Compaction reservation clamping**: Clamped output reservation when `max_tokens >= context_window` so small-window overrides remain valid (`38d5f3f`).
- **Automatic Anthropic `thinking` mapping and compaction summary stripping**: `apply_reasoning_effort` now maps active `reasoning_effort` values on `Provider::Anthropic` to `thinking: { type: "adaptive" }` (and `"off"`/`"none"` to `thinking: { type: "disabled" }`) unless `extra_body.thinking` is explicitly set; `CompactionRuntime::brief` strips `reasoning_effort` and `extra_body.thinking` from compaction summary calls.

### Security

- **Deny `$HOME/.tars/credentials.toml` in `tars-sandbox`**: Added `.tars/credentials.toml` to `HOME_FILES` in `crates/sandbox/src/credentials.rs` so sandboxed shell commands under macOS Seatbelt and Linux Bubblewrap cannot read or write `~/.tars/credentials.toml` even when a session uses an external `--store` directory or `--no-config`.

## [0.2.0] - 2026-11-28

### Added

- **TUI zero-friction startup, `-c`/`--continue`, `-r`/`--resume [SELECTOR]`, `--workspace`, and `/clear` / `/resume` / `/model`**: Interactive `tars` now accepts `-c`/`--continue`, `-r`/`--resume [SELECTOR]`, and `--workspace DIR` in any order (preserving `-p`/`--print` routing precedence), automatically creates and opens a workspace-bound session with dynamic sandbox tools when a default profile is configured (degrading safely on missing credentials while preserving `--no-config` isolation and first-run onboarding), and adds `/clear`, `/resume [selector]` (backed by fresh `list()` + `resolve_session_selector_from_listings`), and `/model [profile]` (`Panel::Models` + `Tab` completion, creating new sessions without mutating existing `SessionDefinition`s).
- **TUI centralized minimalist theme, left-rail tool cards, inline diffs, and `Ctrl-O`**: Added `crates/tui/src/render/theme.rs` (`ACCENT = Color::Cyan`, `MUTED`/`OK`/`ERR`/`WARN`, emoji-free geometric glyphs `◇`/`▸`/`✓`/`✗`/`?`/`○`/`  │ `), paired committed `ToolCall`+`ToolResult` batches into compact left-rail cards with inline `edit_file` / created `write_file` diffs (`MAX_INLINE_DIFF_LINES = 12`, zero workspace disk reads, preserving `spilled preview`/`cleared preview` notices and omitting raw UUIDs from the main view while keeping full materials in `Ctrl-O`/`F6`/`/tools`), and upgraded live `ToolView` rows with `SPINNER_FRAMES` and `Clock`-frozen elapsed timers.
- **TUI live activity strip, compact Chrome, and `◇` thinking indicator**: Replaced `💭` with `◇` in streaming reasoning previews, added a 100 ms tick-driven live activity strip (`◇ Thinking`, `⠋ Running <tool>`, `⠋ Generating` with elapsed timer and zero redraws while idle), compressed the header to 1–2 rows displaying shortened `workspace_root`, and aligned the 4-row base footer (`Running` / permission mode highlighting and display-width truncation).
- **TUI scroll protection, unread output indicator, and fine-grained keyboard scroll**: Preserved scrolled reading position across streaming deltas, material refreshes, and turn completion (`↓ New output · End/PgDn` / `↑ Scrolled (X%) · End to follow`), kept terminal mouse capture off for native text selection, and added `Alt-↑/↓`, `Shift-↑/↓` (3 lines), `Alt-U/D` (half-page), and `Ctrl-Home/End` (plus empty-draft `Home/End`) bindings.
- **TUI `/copy` command and zero-dependency OSC 52 clipboard**: Added `/copy` (last non-empty assistant reply, skipping `Sealed`-only blocks and supporting read-only child-agent views and multi-segment transcript fallback), `/copy code [N]` (1-based fenced code block extraction via `pulldown-cmark`), and `/copy id` (full `conversation_id`, including unopened entries), backed by pure-Rust RFC 4648 Base64 OSC 52 output with automatic `$TMUX` DCS passthrough, `1 MiB` raw payload enforcement, `Tab` subcommand completion, and an injectable test sink.
- **Headless print mode (`tars -p` / `--print`)**: Added a `claude -p`-style headless entry point supporting positional prompts, `--` separator for leading-dash prompts, automatic non-TTY piped `stdin` reading and prompt combination (`"<prompt>\n\n<stdin>"`), automatic interactive stdio approval isolation whenever piped `stdin` is consumed, and persistent continuation via `-c`/`--continue` or `--resume <id|prefix|latest>` (with `--store` / `--no-config` isolation and strict flag-compatibility checks), while preserving bare non-TTY `tars` help behavior and `tars run` backward compatibility.
- **CLI streaming text & NDJSON output (`--stream`, `--stream-json`, `--output-format`)**: Added `OutputFormat` across `tars -p`, `tars run`, and `tars session run` supporting `--stream` (live `ProgressUpdate::Text` deltas on `stdout`, `\n\n` multi-turn separators, pre-`ModelOutputReady` retry notices, and escaped tool/compaction/agent status on `stderr`) and `--stream-json` / `--output-format stream-json` (compact NDJSON events on `stdout` ending with a `result` object preserving all `--json` fields, including on early failures), with mutual-exclusivity conflict detection and unchanged `--json` single-object contracts.
- **Read-only CLI diagnostics (`tars doctor`)**: Exposed `tars_core::doctor::run_diagnostics` as `tars doctor [--config <file> | --no-config] [--profile <name>] [--store <dir>] [--recovery-dir <dir>] [--workspace <dir>] [--json]` with zero network requests, no secret-value echoing, and deterministic exit codes (`0` when `fail == 0`, `1` on diagnostic failure/runtime error, `2` on invalid arguments).
- **Short-ID prefix & `latest` session selector resolution**: Added `SessionHost::resolve_session_selector`, `resolve_session_selector_from_listings`, and `SessionSelectorError` (`EmptySelector`, `NotFound`, `Ambiguous` with up to 5 ranked candidates) following exact ID -> lowercase `latest` -> ASCII case-insensitive unique prefix priority across all `tars session` ID-taking subcommands and `tars -p --resume`.
- **GFM Markdown conversation export (`tars_core::export`, `session export-markdown`, TUI `/export-md`)**: Added `tars_core::export` (`render_conversation_markdown`, `MarkdownExportOptions`, dynamic `safe_backtick_fence` preventing nested fence breakouts, default `tars:prelude:*` & `ToolChange` skipping, sanitized media summaries, and `ReplaceMode::CreateNew` `save_markdown_new`), `ManagedSession::expanded_agent_conversation` for root or child agents, CLI `tars session export-markdown` (`--agent`, `--last N`, `--output`, `--json`), and non-blocking TUI `/export-md [path]` (defaulting to `<recovery_dir>/tars-export-<short-id>-<timestamp>.md` or `<recovery_dir>/tars-export-<short-id>-<agent-slug>-<timestamp>.md` for child agents without overwriting existing files).
- **Precise CLI argument diagnostics, per-subcommand `--help`, and `tars completions`**: Replaced generic CLI parser rejections with flag-specific diagnostics (unknown, duplicate, missing/empty value, inapplicable subcommand option, and mutual exclusion), added dedicated `--help` / `-h` output for `-p`, `run`, `doctor`, `completions`, `tools` subcommands, and all 13 `tars session` subcommands, and added zero-dependency static shell completion generation via `tars completions <bash|zsh|fish>`.
- **TUI rich-text GFM Markdown rendering (`pulldown-cmark` 0.13, `default-features = false`)**: Committed `Role::Assistant` messages (in the active transcript, expanded compaction history, and `/agents` read-only child views) render headings (`H1`–`H6`), nested inline styles (`bold`, `italic`, `strikethrough`, `code`), deduplicated links & image fallbacks, ordered/unordered/task lists with hanging-indent wrapping, nested blockquotes, adaptive horizontal rules, dynamic-width boxed tables (degrading cleanly to stacked cards below 20 columns), and framed code blocks using terminal-neutral styling, while isolating user prompts, tool summaries, system blocks, and raw XML as plain text and preserving `Rows` blocking-pool caching, `ScrollAnchor` stability, `O(1)` tail streaming `Preview`, and double-boundary untrusted text escaping.
- **Pure-Rust single-pass lexical syntax highlighter**: Zero-unsafe `O(n)` code-block and diff highlighter supporting 11 language groups (`rust`/`rs`, `typescript`/`ts`/`tsx`/`javascript`/`js`/`jsx`, `python`/`py`, `go`, `sh`/`bash`/`zsh`/`shell`, `json`/`jsonc`, `toml`, `yaml`/`yml`, `sql`, `c`/`cpp`/`c++`/`h`/`hpp`, and `diff`/`patch`), falling back linearly to plain text for unknown languages or blocks over `64 KiB`.
- **`/tools` & `/summary` detail panel readability**: `/tools` (F6) colors record headers and structurally expands and highlights unified diffs embedded in `write_file`/`edit_file` outputs (including lazily loaded spilled artifacts, immune to string-prefix spoofing) while staying strictly read-only; `/summary` renders the context summary chain as GFM Markdown.
- **Core & CLI session lifecycle (`rename`, `delete`, `fork`)**: Added `validate_session_title` (`MAX_SESSION_TITLE_CHARS = 160`, control-char rejection, explicit clear suppressing auto-derived titles), `SessionStore::{rename_session, delete_session, fork_session_with_lock_check}`, `ManagedSession::rename` (with in-flight save/compaction/close reconciliation), `SessionHost::{rename, delete, fork}`, and `tars session {rename, delete, fork}` CLI subcommands (`--json` included); `delete` unbinds `operations.parent_operation_id` for nested multi-agent cleanup while preserving `workspace_trust`, and `fork` creates physically isolated revision-1 clones (rewriting `HistoryRecord.conversation_id`, copying entry `artifacts`, resetting usage, and downgrading non-initial runtime `full-access` to `ask`) protected by `ForkGuard`.
- **TUI running-turn FIFO prompt queue & `/queue`**: Added per-session in-memory prompt queuing (`MAX_QUEUED_PROMPTS = 8`) during active turns with escaped footer preview (`Queued (N): <preview>`), automatic FIFO submission only after clean `completed` + saved + repair-free turns (without duplicating `input_history`), strict pause on cancellation/failure/timeout/`SaveBlocked`/needs-`/repair`, `/queue [list | pop | clear]`, and `/close`/`/quit` confirmation protection.
- **TUI `/rename`, `/fork`, and `/sessions` safe delete**: Added `/rename <title>` / `/rename --clear`, `/fork [title]` (opening and switching to the isolated fork while keeping the original intact), and `Ctrl-D` / `Delete` inside `/sessions` with `y`/`n` confirmation for unopened sessions (while keeping printable characters bound to `query` filtering).
- **TUI external `$EDITOR` editing (`Ctrl-G` / `/edit`)**: Resolves `$VISUAL` then `$EDITOR` without guessing fallbacks, tokenizes quotes/escapes and spawns directly via `Command::new` (no `sh -c`) against an exclusive `.md` temporary file closed before spawn, explicitly drops/recreates `EventStream` with unconditional terminal restoration, and enforces a `1 MiB` UTF-8 import limit while preserving the draft on errors or non-zero exits.
- **Core multimodal image input, zero-migration SQLite persistence & sidecar export (`tars_core::media`)**: Added magic-byte-verified image ingestion (`PNG`, `JPEG`, `GIF`, `WebP`; bounds `5 MiB`/image, `8`/message, `64 MiB`/session) with `media:sha256:<64hex>` content addressing, `MediaVault` (`MediaResolver` serving both user images and MCP `ToolResult.media` `artifact:<uuid>` blobs), `ManagedSession::submit_with_images` (supporting text + image and image-only turns), atomic `INSERT OR IGNORE` persistence into `artifacts` inside `Writer::commit` (`SCHEMA_VERSION = 1` unchanged), fail-closed reopen digest/magic verification, fork isolation & compaction/cleanup preservation, `GATEWAY_INLINE_IMAGE_LIMIT_BYTES = MAX_IMAGE_BYTES + 3` preserving exact `5 MiB` inline images while omitting raw image bytes on compaction summary calls, and sidecar `.media/` export/load (`export_session_materials`, `save_new_with_media`, `load_with_media`).
- **CLI multimodal `--image` & sidecar reporting**: Added repeatable `--image <PATH>` to `tars run` and `tars session run` (allowing text + images or image-only submissions), sanitized media summaries in `tars session history` (`--json` preserving native structures), and `.media/` sidecar export reporting in `tars session export-materials`.
- **TUI `/image`, paste/drag-and-drop detection & image queue**: Added `/image [<path> | remove <n> | clear]` (with `Tab` local path completion), automatic `Event::Paste` local image path detection (supporting quotes and backslash escapes with lossless plain-text fallback), `QueuedPrompt` (`VecDeque<QueuedPrompt>`) running-turn queuing with `/queue pop` restoration and `[N image(s)]` preview badges, a height-aware composer `Images:` attachment bar included in `has_draft()` close/quit guards, and control-escaped media badges in `Transcript` and `HistoryView`.
- **Folder trust startup wizard, welcome card, `/trust`, `tars trust`, and full-surface tiered `Ctrl+C` exit**: Added SQLite schema v2 `trusted_workspaces` table and `SessionHost` folder-trust APIs (`is_workspace_trusted`, `trust_workspace`, `revoke_workspace_trust`, `list_trusted_workspaces`), startup folder-trust prompt (`Do you trust the files in this folder?`) with `n`/`Esc`/`Ctrl-C` clean exit without writing config or trust records, minimalist welcome card with `✓ Trusted` badge, `tars trust [list|revoke]` CLI and `/trust` TUI command, and full-surface tiered `Ctrl+C` exit semantics (cancel running turn / close overlay / clear draft / armed double-press exit with 2s countdown, preserving unsaved-draft guards).
- **Isolated `0600` credentials store (`credentials.toml`), `tars auth`, `--credential`, and hot-reloaded `/provider` wizard**: Added `CredentialRef::Store`, private `0600` `credentials.toml` store with atomic writes and zero plaintext CLI/config/SQLite persistence, `tars auth {set, list, remove, path}` (interactive no-echo TTY prompt or `--stdin`), `--credential <name>` across CLI subcommands, `SessionHost::update_runtime_config` in-place runtime hot reload, and a 3-step TUI `/provider` wizard (`SelectPreset` -> `Configure` -> `SelectModels`) covering 7 presets (`openai`, `anthropic`, `openrouter`, `deepseek`, `xai`, `gemini`, `ollama`) plus `Custom`.
- **Multi-model profile support, `/models` endpoint discovery, and expanded `/model` switcher**: Added optional `models = [...]` under `[profiles.<name>]`, bounded `/models` endpoint discovery (`derive_models_url` + `fetch_available_models`, 10s timeout, 4 MiB cap, zero redirect/key echoing) in the `/provider` wizard with live search, `Space` multi-select, custom model fallback, and `Ctrl-R` retry, plus expanded `/model [profile | profile:model | model]` selection preserving colon-containing model IDs (such as `qwen3:8b`).
- **Inline approval/trust cards, `@` workspace file completion, `/find`, `/sessions` filter, and grouped `/help`**: Replaced modal approval and `.tars/` trust overlays with single-border bottom-anchored inline cards keeping the conversation visible above (with red border/warning for `outside_sandbox` approvals and preserved 500 ms confirmation guard), added non-blocking `@` floating workspace file completion backed by bounded `nofollow` Unix handle-relative traversal (skipping `.git`/`.hg`/`.svn`/`.jj`), added in-conversation `/find [query]` (`Ctrl-F`) with UTF-8 case-folding span highlights over in-memory wrapped rows, upgraded `/sessions` with 8-character short IDs, workspace labels, and `Tab` current-workspace filtering, and grouped `/help` into 5 Markdown sections.

### Changed

- **Isolated credential resolution (breaking change for implicit shell env vars)**: Dropped implicit fallback to shell `OPENAI_API_KEY` / `ANTHROPIC_API_KEY`. Configure credentials via `tars auth set <name>` or TUI `/provider`, or explicitly opt in to environment variables with `--api-key-env <VAR>` / `api_key_env = "<VAR>"` for CI and headless automation.
- **In-place `/new` (`F2`) and `/clear`**: `/new` (`F2`) and `/clear` now create a fresh persistent session directly in place inheriting the current open session's model and settings (or the active default preset, opening `/provider` when unconfigured), without rewriting existing `SessionDefinition`s.

### Removed

- **Legacy 11-field TUI new-session `Form`**: Removed `Panel::Form` in favor of in-place `/new` and the 3-step `/provider` wizard.

### Fixed

- **Save completion writer-gate release ordering**: Released `writer_gate` before signaling save completion in `tars-core` so immediate `fork()` calls after `wait_saved()` no longer race the lock.
- **Bottom composer visibility & floating `/` completion**: Kept the bottom composer immediately typable with a visible cursor and floated the `/` slash-command popup above the composer without obscuring the input line.

### Known limitations

- **Linux glibc baseline**: Prebuilt Linux release archives are built in `ubuntu:22.04` containers and require `glibc >= 2.35` (for example, Ubuntu 22.04+ or Debian 12+); older distributions should build from source.
- **Windows support**: Windows workspace tools, sandbox backend (`run_command` / `search_text`), prebuilt archives, and Windows CI are not yet implemented or verified.
- **Desktop GUI**: Not yet built.
- **Distribution & signing**: No Homebrew tap, Cargo-binstall metadata, or Apple Developer ID signing / notarization yet.

## [0.1.0] - 2026-11-26

### Added

- **Unified `tars` binary & TUI UX**: Single `tars` entry point combining interactive terminal mode (first-run setup wizard, `/doctor`, `/init`, `/new`, `/sessions`, `/agents`, `/mode`, `/compact`, `/summary`, `/tools`, `/status`, `/help`) with scriptable CLI subcommands (`run`, `session`, `tools`).
- **Multi-protocol `causa 0.3` runtime**: Support for `openai-chat`, `openai-responses`, and `anthropic` protocols with custom endpoints, environment-variable-only API keys, prompt caching (`CacheDirective::StablePrefix`), and bounded pre-`Done` mid-stream transient retry.
- **Workspace tools & platform sandboxing**: Built-in `list_directory`, `read_file`, `find_files` (`.gitignore`/`.ignore`-aware BFS discovery), `search_text`, `write_file`, `edit_file`, and `run_command` behind four permission modes (`read-only`, `ask`, `accept-edits`, `full-access`), read-before-write guards, layered command rules, macOS Seatbelt, and Linux Bubblewrap (`bwrap`) + `seccomp-BPF` sandboxes.
- **Consent-gated external `rg` resolution**: Default `[external_tools] rg = "auto"` checks a SHA-256-verified managed copy first, falls back to compatible `rg >= 14` on `PATH`, and prompts before downloading pinned ripgrep `15.2.0`.
- **Long-session compaction & recall**: Automatic and manual LLM summarization, zero-LLM micro-compaction (`micro-compact`) with cache-safety gates, temporary frame trimming fallback, persistent `recall` tool, and history expansion.
- **SQLite v3 store & multi-agent collaboration**: Embedded WAL SQLite store (`tars.db`) with OS advisory locks, `import-legacy` for `tars-session-v2.4` JSON files, unified prelude + multi-directory `load_skill` skills, and event-driven sub-agent delegation (`spawn_agent`, `message_agent`, `read_agent`, `cancel_agent`) with monotonic narrowing and `.tars/agents/*.md` workspace trust.
- **Opt-in programmatic tool calling (`run_code`)**: Sandboxed ES2020 QuickJS runtime for read-only multi-step orchestration across workspace tools, `recall`, and read-only MCP tools.
- **MCP client support**: Standalone `mcp.json` configuration with `${VAR}` expansion, stdio/HTTP transports, `McpToolAnnotations` classification, and per-tool approval policy.
- **Release pipeline & POSIX installer**: Added `[profile.dist]` in `Cargo.toml`, `.github/workflows/release.yml` (4-target native builds with `ubuntu:22.04` container glibc 2.35 baseline on Linux, whitelist archive checks, `SHA256SUMS.txt`, SLSA build provenance, and `workflow_dispatch` dry-run), and `install.sh` with mandatory SHA-256 verification and atomic replacement.

### Fixed

- **External `rg` version probe on Linux**: Added a bounded retry for transient `ETXTBSY` (`ExecutableFileBusy`) errors when probing freshly written or installed `rg` binaries.

### Known limitations

- **Linux glibc baseline**: Prebuilt Linux release archives are built in `ubuntu:22.04` containers and require `glibc >= 2.35` (for example, Ubuntu 22.04+ or Debian 12+); older distributions should build from source.
- **Windows support**: Windows workspace tools, sandbox backend (`run_command` / `search_text`), prebuilt archives, and Windows CI are not yet implemented or verified.
- **Desktop GUI**: Not yet built.
- **Distribution & signing**: No Homebrew tap, Cargo-binstall metadata, or Apple Developer ID signing / notarization yet.
