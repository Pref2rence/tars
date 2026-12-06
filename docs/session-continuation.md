# Interrupted-session repair

## Why repair is needed

When a turn is cancelled or hits a deadline mid-execution, tool call declarations may already exist in `Context` while their results stay in an uncommitted batch (or were lost across process restart). New submissions require all trailing tool declarations to be paired; until resolved, TARS rejects new input without appending materials or registering work (idempotent replay of an identical retained request key still takes precedence).

Inspection, planning, and applying repairs use TARS's shared application gate (`inspect_repair` → `plan_repair` → `apply_repair` → `save`) without calling the model or re-executing historical tool calls.

## Handling choices and side-effect cautions

| Choice | When available | Behavior & guarantees |
| --- | --- | --- |
| **Adopt original result** | Same open instance still holds uncommitted batch for formally assembled built-in tools | Preserves original `BlockId`, status, output, and notes in declaration order; removes any remaining result-less declarations |
| **Remove unpaired declarations** | Always available (including after reopen or for batches with MCP / `spawn_agent` calls) | Drops result-less tool declarations (and strips newly orphaned trailing sealed thinking blocks while keeping earlier/text-backed thinking untouched) |
| **Keep original materials** | Always | Closes preview without altering materials or claiming the batch |

**Side-effect cautions:**
- Removing a declaration only omits it from subsequent prompt frames; it **never** proves the operation did not execute.
- Interrupted or removed `write_file` / `edit_file` calls attach a caution reminding the model/user to re-read the target file (atomic rename leaves either old or new bytes, never half-written content), and workspace auto-repair clears cached read observations for affected files.
- Interrupted or removed `run_command` (including commands still queued at cancel time) or MCP calls attach a caution that workspace or external server state may have changed.
- Rejected results (preflight, mode, or user denial) are normal settled results and carry no uncertain side-effect warning.

## Auto-repair tiers

- **Safe (auto-repaired on submit in TUI)**: zero fatal material issues and every unpaired call is a built-in read-only tool (`list_directory`, `read_file`, `search_text`, `find_files`, `recall`, `load_skill`) or an already-settled non-side-effect result in an adoptable batch.
- **NeedsConfirmation**: involves uncertain file writes, `run_command`, or external (`mcp` / `spawn_agent`) calls. Prompts once on submit (`Enter` repair & send, `w` remember auto-repair for this workspace in SQLite `workspace_repair_preferences`, or `Esc` cancel).
- **Blocked**: orphan results, duplicate IDs, wire ambiguity, missing media/artifacts, or protocol validation failures—never auto-repaired and must be resolved explicitly.

## TUI and CLI usage

- **TUI**: Submit directly (triggers tiered auto-repair or guided prompt), or press `F7` / `/repair` to inspect, switch between adopt/remove (`a`/`r`), toggle raw IDs (`d`), or revoke workspace auto-repair (`u`). New previews enforce a `0.5 s` accidental-confirm guard.
- **CLI** (always removal-only, since cross-process uncommitted batches cannot be adopted):

```sh
# 1. Dry-run (default): inspect and print plan + persistent expected revision N
tars session repair "$SESSION_ID" --store ./data --json

# 2. Apply explicitly using revision N under the exclusive write lock
tars session repair "$SESSION_ID" --store ./data --apply --expected-revision N --json

# 3. Continue work in a separate invocation
tars session run "$SESSION_ID" --store ./data --input 'Continue'
```
