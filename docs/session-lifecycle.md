# Session lifecycle and durability

## Creation, reopening, and overrides

- **Frozen `SessionDefinition`**: Creation validates and saves model profile, endpoint, credential reference (never plaintext keys), workspace root, bound tools, limits, `prompt_cache`, `code_execution`, and initial `permission_mode`. Neither creating nor reopening sends a model request.
- **Runtime overrides**: Reopening always restores the saved `SessionDefinition` (and fails closed if the bound workspace directory is missing). Runtime `/model` switches, `/effort` overrides, `permission_mode` changes (with runtime `full-access` downgrading to `ask` unless `full-access` was the initial mode), and `auto_compact` toggles persist separately without mutating the original definition.
- **Zero auto-replay on reopen**: Reopening never restores old in-flight work tables or re-runs uncommitted tool calls; stale active multi-agent operations reconcile to `Interrupted`, and pending idle wakeups downgrade to wait for the next explicit user turn.
- **Historical agent results**. The first reopen with operation history validates the session’s operation metadata and saves counts and maximum depth for each agent. Later reopens validate newly appended operations. Editing, replacing or deleting summarized rows invalidates the affected summaries. Databases with older operation summaries rebuild them once, on the next reopen of each session with operation history. TARS resolves MCP inheritance from the newest valid spawn request on each reopen. It loads individual operations on demand for duplicate detection and ancestry checks. Cancelling a historical operation also loads its descendants to suppress pending wakeups. Completed and other terminal operations keep their result text in SQLite. Reading a result, replaying a synchronous request, or cancelling an already finished operation loads the requested result on demand.

## Execution vs. persistence

```text
submit -> Dirty -> WorkResult::Finished -> freeze returned Context -> Saving
                                                                      ├─ confirmed -> Saved -> next turn admitted
                                                                      └─ error -> SaveBlocked (retry_save / emergency export)
```

- Execution completion (`Finished`) and persistence (`Saved`) are independent facts: a failed save never marks a completed turn as failed, and retrying a save (`retry_save` / TUI `Ctrl-R`) commits the frozen snapshot without re-calling the model.
- A missing write acknowledgment can leave the outcome uncertain even if SQLite committed the change. TARS keeps the save blocked while it cannot confirm the result. If retry still fails, export the current materials before deciding whether to discard local changes. Discard cannot undo a committed write.
- Each open session runs at most one active root work at a time (checked against the request-key deduplication table; `Conflict` on mismatched args with a retained key).
- Dropping a `ManagedSession` handle does not abort closing supervision, though process termination without awaiting save/close cannot guarantee persistence.

## SQLite store and concurrency

- **WAL + exclusive write lock**: Persistent state lives in `<store>/tars.db` (SQLite v3 WAL, with tables covering sessions, agents, operations, outbox events, compaction `history_records`, content-addressed media & spilled `artifacts`, trust layers, `prompt_history`, and turn `checkpoints`). Open/mutating sessions hold `<store>/locks/<uuid>.lock` via OS advisory locks (`BEGIN IMMEDIATE` transactions) and refuse to degrade to unlocked writes.
- **Operation indexes**. Older v9 databases build two partial indexes on the first writable reopen with operation history. This one-time step examines operations across the database. SQLite triggers track appends for sessions with cached totals. The cache and indexes use the existing v9 format.
- **Idle child summaries**. When a child saves materials through the outbox, TARS writes its listing summary in the same transaction if the Context has no managed media or spilled artifacts and its history is empty. Children with history, media or spilled outputs get a summary after a complete reopen scan and successful cleanup. The summary includes the keys and sizes of verified images. Changes to the agent, its history records or its artifacts invalidate the summary. Missing dependency triggers force revalidation of affected summaries across the database.
- **Lock-free read-only queries**: `session list`, `show`, `history`, `export-markdown`, and `read_agent` read WAL snapshots without acquiring `<uuid>.lock` or resolving credentials.
- **Turn checkpoints**. Reopening reads the latest root checkpoint number. The TUI reads earlier checkpoints one page at a time, including all file details for each turn on the page. The CLI rewind list and non-Git workspace diff still load the full history on demand. A rewind reads file details from the selected turn onward. Invalid details can therefore surface at inspection or rewind time. Missing or mismatched file pre-images block restoration even with `--force`. Conversation rewind still checks the current Context and compaction history.
- **Archive cleanup**. The first writable reopen with archived history validates each document and indexes its media and artifact references. Later reopens use checksummed references for unchanged documents. SQLite triggers invalidate entries when records change. Missing triggers cause a rebuild. TARS commits new index entries and removes orphaned history and artifacts in one transaction after verifying media. Reading a document on demand validates its full contents. If an indexed document is missing, TARS skips cleanup for that agent. Expanding missing history can still fail.
- **Archived images**. Reopening loads current images for the main agent and children undergoing a scan. An unchanged idle child with a verified summary registers its current and archived images against quota and loads the bytes on first use. For images referenced only in archived history, TARS verifies the bytes on the first writable reopen and after SQLite changes to those images. Subsequent reopens check the stored verification marker and image key. Archived images still count toward the media quota. The first request for an archived image reads and checks its size, format and SHA-256 before keeping it in memory. Damage that bypasses SQLite triggers may surface only at that point.
- **Legacy import**: Older `tars-session-v2.4` JSON files are never auto-rewritten; use `tars session import-legacy` to import explicitly or `tars session export-materials` to extract detached Context + `.media/` sidecars.
- **Rename / fork / delete**: Operations acquire the session lock (unless open via `SessionHost`); `fork` clones definition, Context, history, and media under a fresh UUIDv7 without child operational history; `delete` cascades across agent/history/artifact rows while keeping `trusted_workspaces` and `workspace_trust`.

## Multi-agent convergence

- On reopen, TARS restores the main agent and children with pending inbox events immediately. Listing idle children uses saved summaries. After an eligible save or a successful scan, an unchanged idle child can reopen without loading its Context or history index. Reading, editing, repairing or messaging the child loads the saved definition, Context and history index together from the matching agent revision. The summary contains no model settings or permissions. A failed read leaves the child available for retry. Other children still undergo media checks at reopen.

- Child spawns (`spawn_agent` / `message_agent`) persist via transactional outbox and notify parents through a causal `agent_events` inbox (mid-turn `<task-notification>` injection or 7-guard idle reactive wakeup capped at 16 auto-wakeups per user turn cycle, with 50 ms sibling debounce).
- If a child result or background command notification could not be saved, resolve the storage problem and retry with `Ctrl-R` in the TUI. After confirmation, the open session can deliver the notification without reopening. Retrying the save does not rerun the completed work. An eligible notification can wake an idle parent and start a new turn.
- If a child launch already returned an error and a later save retry confirms the launch was recorded, TARS marks that unstarted operation `Interrupted`. The save retry does not start it.
- A pending notification stays in SQLite until the receiving turn saves its materials. If the process exits first, the next explicit turn can receive it. After a successful save, later turns can still see the notification in history without receiving another copy.
- Explicit cancellation, deadline expiry, or session close (`Save` or `DiscardLocal`) cascades cancellation across active child tasks and awaits settlement; normal parent completion respects each child's `on_parent_complete` (`continue` or `cancel`).

## Usage and streaming boundaries

- **Token accounting**: Every outbound request (including pre-`Done` retries) increments call counts, while cumulative token usage records non-overlapping `input`, `cache_read`, `cache_write`, and `output` (reasoning tokens are part of `output`; unreported fields remain `null` / `"not reported"`, never `0`).
- **Ephemeral streaming**: Progress broadcasts (`subscribe_progress`) are bounded and losable (`Lagged` drops old previews); authoritative results always come from `observe`/`wait` and the returned `Context`.

## Durability limits

- Per-record / per-agent material JSON payloads are capped at `64 MiB` on read/write (recovery exports write over-limit Context completely while warning that direct re-import is unsupported).
- Verified guarantees cover crash-safe SQLite commits and atomic file replacements after normal process interruption; TARS does **not** guarantee durability across power loss (`fsync` directory-entry gaps), network filesystems, cross-host shared locks, or external process rollback of side effects.
