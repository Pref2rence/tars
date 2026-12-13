# Terminal interface (TUI)

`tars` opens the full-screen terminal interface when started on an interactive TTY without a subcommand (supports `-c` / `--continue`, `-r` / `--resume [selector]`, `--workspace DIR`, `--config FILE`, `--no-config`, `--profile NAME`, `--code-execution`, `--no-code-execution`).

## Startup and folder trust

1. TARS checks managed/system `rg` status (never auto-downloading without consent) and probes terminal background polarity (`OSC 11`) when `[tui] theme = "auto"`.
2. On default launch without `-c` / `-r`, an untrusted bound folder pauses at the **Folder Trust** gate (`500 ms` accidental-confirm guard). Trusting a folder never trusts `<workspace>/.tars/` configs or modifies `config.toml`.
3. Once trusted (or resumed), TARS auto-opens a session if a profile is configured, or shows the welcome screen guiding to `/provider`.

## Cancel and exit semantics

- **`Esc` never exits TARS**: closes the open modal/menu/card, cancels an active turn or clarification, or backs up one wizard step.
- **`Ctrl+C` acts top-down by active layer**: dismisses splash/confirmations → declines trust/approval prompts → cancels an in-flight turn (entering a `1.5 s` grace window) → when idle (including `< 30×12` screens or open panels), saves and exits cleanly. Key-repeat events are ignored so holding `Ctrl+C` does not insert text or double-exit.

## Providers, models, and sessions

- **`/provider`**: lists configured profiles (`Enter` to edit in place) and `+ Add model provider` (7 presets + `Custom`) across a 4-step flow (`Preset` → `Connection & API Key` → `/models` live search & `Space` multi-select → per-model `Max output tokens`, `Context window`, `Thinking` effort chips, and `Default effort`). Saves secrets into `0600` `credentials.toml`, writes `config.toml` atomically, hot-reloads active host config, and zeroizes key buffers on exit/cancel. Refused under `--no-config`.
- **`/model [profile | profile:model | model]`**: switches the active idle session's model **in place** without mutating the frozen initial `SessionDefinition`, persisting the active override in SQLite and stripping incompatible sealed thinking blocks on cross-provider switches. Refused while a turn, compaction, rewind, fork, or save is running.
- **`/new` (`F2`), `/clear`, `/resume`, `/sessions`, `/rename`, `/fork`**: `/new` and `/clear` start a fresh persistent session inheriting current effective settings; `/sessions` filters by title, model, workspace, or ID (`Tab` toggles workspace filter, `Delete`/`Ctrl-D` deletes closed unlocked sessions).

## Commands and shortcuts

Type `/` on an empty composer (or `F1` / `Ctrl-P`) for commands and `/skill:<name>` entries; press `?` on an empty composer for shortcuts.

| Area | Keys / Commands |
| --- | --- |
| **Editing & submit** | `Enter` / `Ctrl-S` submit (FIFO queues up to 8 prompts while a turn runs); `Ctrl-J` newline; `Ctrl-G` / `/edit` external `$VISUAL`/`$EDITOR`; `Ctrl-Z`/`Ctrl-Y` undo/redo; large pastes collapse into atomic chips |
| **Files, search, copy** | `@` floating workspace file popup; `Tab` completes `/command`, args, and `@path`; `Ctrl-F` / `/find` searches visible transcript; drag-select auto-copies via OSC 52 + clipboard; `/copy [code [N] \| id]` |
| **Prompt history** | `↑` / `↓` at editor edges steps through cross-session SQLite `prompt_history`; `Ctrl-R` opens incremental reverse search (`Ctrl-S` toggles workspace filter) |
| **Scrolling & views** | `PageUp`/`Down`, `Alt-U`/`D`, `Alt-↑`/`↓`, mouse wheel; sticky `› <prompt>` top bar; `Ctrl-O` / `F6` / `/tools` full tool payloads; `Shift-Tab` cycles `ask` ↔ `workspace-access`; `/mode`, `/effort`, `/thinking`, `/theme`, `/notify` |
| **Session & diagnostics** | `/context`, `/compact`, `/auto_compact`, `/summary`, `/rules`, `/doctor`, `/trust`, `/init`, `/export-md [path]`, `/status`, `/help` |
| **Lifecycle** | `F3` open selected; `F4` switch session; `F5` refresh; `F7` / `/repair` repair interrupted turn; `Ctrl-W` close; `Ctrl-Q` quit |

Inline approval, `ask_user`, and `.tars/` trust cards replace the composer while keeping the transcript visible above (enforcing a `500 ms` confirm guard on trust/repair/approval cards).

## Diff, rewind, MCP, agents, and shell

- **Shell (`!` / `!!`) & `Ctrl-B`**: `! <cmd>` runs silent workspace shell; `!! <cmd>` attaches output to the next prompt; `Ctrl-B` backgrounds an active foreground `run_command` or `!`/`!!` command into the session's background shell registry.
- **`/diff` & `/rewind`**: inspects Git or checkpoint diffs and rewinds `Both`, `Conversation only`, or `Files only` (failing closed on disk modification conflicts unless forced; `run_command` effects are not checkpointed). In `/rewind`, checkpoints appear newest first, 20 per page. Use PgDn for older turns, PgUp for newer ones and ↑/↓ or j/k to select within a page. Esc closes the picker even during loading.
- **`/mcp`**: inspects session/global servers, reconnects (`r`), toggles server activation for the current session only (`Space`), or adds `${VAR}`-clean entries (`a`).
- **`/agents`**: switches to read-only child agent transcripts live or cancels active child operations (`x`).
- **Images**: `/image <path>`, drag-dropped image paths, or `Ctrl-V`/`Alt-V` clipboard paste attach PNG/JPEG/GIF/WebP (up to 5 MiB each, 8 per turn).

## Save-failure recovery and terminal limits

- **Save recovery**: If persistence fails (`SaveBlocked`), the write lock and pending snapshot remain open—fix the store issue and press `Ctrl-R` to retry saving without re-calling the model, `Ctrl-E` to export `tars-recovery-<uuid>.json` (never overwriting), or `Ctrl-D` (`y` to confirm) to discard local unconfirmed changes (never rolling back committed records).
- **Terminal cleanup**: Catchable panics or terminal I/O errors restore raw terminal mode, attempt save or emergency export, and exit `1`. An uncatchable `SIGKILL` cannot guarantee unsaved state recovery.
- **IME / scrollback**: Alternate-screen Ratatui UI with no native terminal scrollback; grapheme-aware editing is tested via PTY fixtures, while OS IME candidate windows vary by terminal emulator.
