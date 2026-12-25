# Terminal interface (TUI)

`tars` opens the full-screen terminal interface when started on an interactive TTY without a subcommand (supports `-c` / `--continue`, `-r` / `--resume [selector]`, `--workspace DIR`, `--config FILE`, `--no-config`, `--profile NAME`, `--code-execution`, `--no-code-execution`, `--web-search`, `--no-web-search`).

## Startup and folder trust

1. TARS checks managed/system `rg` status (never auto-downloading without consent) and probes terminal background polarity (`OSC 11`) when `[tui] theme = "auto"`.
2. On default launch without `-c` / `-r`, an untrusted bound folder pauses at the **Folder Trust** gate (`500 ms` accidental-confirm guard). Trusting a folder never trusts `<workspace>/.tars/` configs or modifies `config.toml`.
3. Once trusted (or resumed), TARS auto-opens a session if a profile is configured, or shows the welcome screen guiding to `/provider`.

## Cancel and exit semantics

- **`Esc` never exits TARS**: closes the open modal/menu/card, cancels an active turn or clarification, or backs up one wizard step.
- **`Ctrl+C` acts top-down by active layer**: dismisses splash/confirmations → declines trust/approval prompts → cancels an in-flight turn (entering a `1.5 s` grace window) → when idle (including `< 30×12` screens or open panels), saves and exits cleanly. Key-repeat events are ignored so holding `Ctrl+C` does not insert text or double-exit.

## Providers, models, and sessions

- **`/provider`**: lists configured profiles (`Enter` to edit in place) and `+ Add model provider` (7 presets + `Custom`) across a 4-step flow (`Preset` → `Connection & API Key` → `/models` live search & `Space` multi-select → per-model `Max output tokens`, `Context window`, `Thinking` effort chips, and `Default effort`). Saves secrets into `0600` `credentials.toml`, writes `config.toml` atomically, hot-reloads active host config, and zeroizes key buffers on exit/cancel. Refused under `--no-config`.
- **`/web_search [on | off | default]`**: toggles web search for the active conversation (`on` enables native server search on `openai-responses`/`anthropic` or client `web_search` on DeepSeek/Chat, `off` disables both, `default` restores profile/preset defaults) without rewriting `config.toml`; invoked without arguments, opens the `/web_search` settings panel (`Status: <on|off|auto>` adjusted with `←`/`→` + `Current web search backend` → provider picker with built-in DeepSeek Search and `+ Add custom search provider` → API key / endpoint setup saved in `0600 credentials.toml` and `config.toml`, taking effect immediately on the next turn).
- **`/model [profile | profile:model | model]`**: switches the active idle session's model **in place** without mutating the frozen initial `SessionDefinition`, persisting the active override in SQLite and stripping incompatible sealed thinking blocks on cross-provider switches. Refused while a turn, compaction, rewind, fork, or save is running.
- **`/new` (`F2`), `/clear`, `/resume`, `/sessions`, `/rename`, `/fork`**: `/new` and `/clear` start a fresh persistent session inheriting current effective settings; `/sessions` filters by title, model, workspace, or ID (`Tab` toggles workspace filter, `Delete`/`Ctrl-D` deletes closed unlocked sessions).

On larger screens, the landing view shows the most recently updated titled, closed session in the same workspace when available. Use `/sessions` to browse and reopen sessions.

## Commands and shortcuts

Type `/` on an empty composer (or `F1` / `Ctrl-P`) for commands; press `?` on an empty composer for shortcuts. The initial menu hides aliases and advanced shortcuts. Type their names to find them, including `/queue`, `/image`, `/resume`, `/clear`, `/help` and `/provider`. Wide command menus show categories until you start filtering. Matching text is underlined.

Command panels slide up above the composer over 140 ms. Short menus size to their choices. Longer reports such as `/help`, `/context` and `/tools` use a larger scrollable panel. Use ↑/↓ or PageUp/PageDown to read them. Configuration forms expand in the same place. Folder trust, approvals and confirmation prompts keep their separate controls.

For `/model`, `/sessions`, `/provider`, `/mode` and `/effort`, use ↑/↓ and Enter to select. Type to filter models or sessions without changing your draft. Esc returns to the previous list when you chose a suggestion, or to the composer after a fully typed command. Adding or editing a provider opens the configuration steps in the panel. The effort picker lists the active model’s enabled levels, off and default. Direct arguments such as `/effort high` still work.

- `/sessions [ID or prefix]` opens the session picker or resumes a session. `/model` includes provider setup.
- `/settings` groups theme, notifications and thinking preview. Direct commands `/theme`, `/notify` and `/thinking` remain available.
- `/context` shows usage and automatic compaction settings. Use `/context summary` or `/context auto [on | off | PERCENT]` for details and changes.
- `/export` opens a format picker. `/export md [path]` and `/export-md [path]` export Markdown. Use `/export recovery` for the previous recovery export action.
- While a turn runs, sending another message queues it automatically. `/queue` lists queued messages, `/queue pop` retrieves the next one, and `/queue clear` removes all waiting messages.

| Area | Keys / Commands |
| --- | --- |
| **Editing & submit** | `Enter` / `Ctrl-S` submit (FIFO queues up to 8 prompts while a turn runs); `Ctrl-J` newline; `Ctrl-G` / `/edit` external `$VISUAL`/`$EDITOR`; `Ctrl-Z`/`Ctrl-Y` undo/redo; large pastes collapse into atomic chips |
| **Files, search, copy** | `@` floating workspace file popup; `Tab` completes `/command`, args, and `@path`; `Ctrl-F` / `/find` searches visible transcript; drag-select auto-copies via OSC 52 + clipboard; `/copy [code [N] \| id]` |
| **Prompt history** | `↑` / `↓` at editor edges steps through cross-session SQLite `prompt_history`; `Ctrl-R` opens incremental reverse search (`Ctrl-S` toggles workspace filter) |
| **Scrolling & views** | `PageUp`/`Down`, `Alt-U`/`D`, `Alt-↑`/`↓`, mouse wheel; sticky `› <prompt>` top bar; `Ctrl-O` / `F6` / `/tools` full tool payloads; `Shift-Tab` cycles `ask` ↔ `workspace-access`; `/mode`, `/effort`, `/thinking`, `/theme`, `/notify` |
| **Session & diagnostics** | `/context`, `/compact`, `/auto_compact`, `/summary`, `/rules`, `/doctor`, `/trust`, `/init`, `/export-md [path]`, `/status`, `/help` |
| **Lifecycle** | `F3` open selected; `F4` switch session; `F5` refresh; `F7` / `/repair` repair interrupted turn; `Ctrl-W` close; `Ctrl-Q` quit |

Inline approval, `ask_user`, and `.tars/` trust cards (including `.tars/workspace.toml` and `replace_all` / `tools` / `mcp` / `model.profile` highlights on `.tars/agents/*.md`) replace the composer while keeping the transcript visible above (enforcing a `500 ms` confirm guard on trust/repair/approval cards).

## Diff, rewind, MCP, agents, and shell

- **Shell (`!` / `!!`) & `Ctrl-B`**: `! <cmd>` runs silent workspace shell; `!! <cmd>` attaches output to the next prompt; `Ctrl-B` backgrounds an active foreground `run_command` or `!`/`!!` command into the session's background shell registry.
- **`/diff` & `/rewind`**: inspects Git or checkpoint diffs and rewinds `Both`, `Conversation only`, or `Files only` (failing closed on disk modification conflicts unless forced; `run_command` effects are not checkpointed). In `/rewind`, checkpoints appear newest first, 20 per page. Use PgDn for older turns, PgUp for newer ones and ↑/↓ or j/k to select within a page. Esc closes the picker even during loading.
- **`/mcp`**: inspects session/global servers (showing `deferred` vs. `eager` loading status for connected servers and per-server `defer` overrides), reconnects (`r`), toggles server activation for the current session only (`Space`), or adds `${VAR}`-clean entries (`a`). `tool_search` invocations render concisely in the transcript with query text and activated tool counts.
- **`/agents`**: switches to read-only child agent transcripts live or cancels active child operations (`x`).
- **Skills** — `/skills` groups discovered skills by source directory. Project `.tars/skills` takes precedence over `.agents/skills`, then configured directories. Only the winning entry for each name appears. Type to filter names and descriptions, use ↑/↓ to select, `Ctrl+P` / `Ctrl+N` to jump between source headings and `Ctrl+A` / `Ctrl+E` to reach the first or last skill. PgUp/PgDn and Home/End also work. Press → to inspect the file path and bundled resource names, then Esc to return. Enter or Tab inserts a reference at the cursor without sending.
- In an idle session, press `Ctrl+T` to disable or enable the selected name. Disabled skills stay visible with `[off]` and are excluded from completion, future catalog updates and `load_skill`. This keeps earlier messages and loaded instructions in history. Disabling a name covers all sources with that name.
- Use `/skills add /path/to/skills` to attach a local directory containing `<name>/SKILL.md` packages. Use `/skills remove /path/to/skills` to detach a configured source. Both accept absolute paths or `~/`. Attach only trusted directories. A later configured source wins over an earlier one, and project sources keep precedence. These commands leave the files and global configuration untouched. Persistent sessions save their source list and disabled names.
- For ordinary messages, the model decides which skills to load from the available catalog using `load_skill`. The TUI leaves the message unchanged unless you explicitly reference a known skill.
- The picker marks references in the editor with `[draft]`. The root session’s latest load record adds `[loaded]` for a matching digest or `[version differs]` if the catalog entry differs. These markers do not trigger a load or scan the filesystem.
- In a normal message, type `$` to complete a skill name. Combine space-separated references such as `$review $check inspect the diff`. TARS asks the model to load each known skill once in first-mention order. Unknown names remain plain text. The legacy `/skill:<name> [request]` command still works.
- **Images**: In an open session, select a PNG, JPEG, GIF or WebP file in the `@` workspace menu. Enter attaches it to the draft without sending. Tab inserts only its path. Use `/image remove N` or `/image clear` to remove attachments. `/image <path>`, drag-dropped image paths, or `Ctrl-V`/`Alt-V` clipboard paste attach PNG/JPEG/GIF/WebP (up to 5 MiB each, 8 per turn).

## Save-failure recovery and terminal limits

- **Save recovery**: If persistence fails (`SaveBlocked`), the write lock and pending snapshot remain open—fix the store issue and press `Ctrl-R` to retry saving without re-calling the model, `Ctrl-E` to export `tars-recovery-<uuid>.json` (never overwriting), or `Ctrl-D` (`y` to confirm) to discard local unconfirmed changes (never rolling back committed records).
- **Terminal cleanup**: Catchable panics or terminal I/O errors restore raw terminal mode, attempt save or emergency export, and exit `1`. An uncatchable `SIGKILL` cannot guarantee unsaved state recovery.
- **IME / scrollback**: Alternate-screen Ratatui UI with no native terminal scrollback; grapheme-aware editing is tested via PTY fixtures, while OS IME candidate windows vary by terminal emulator.
