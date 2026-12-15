# Context

Conversation context assembly, lossless and lossy compaction, spilled artifacts, runtime system reminders, and media storage.

## Language

**Session Prelude**:
The deterministic leading system and dynamic environment prefix injected into a **Conversation** and refreshed incrementally without breaking prompt caches.
_Avoid_: System prompt, preamble

**Compaction History**:
The chain of archived context rewrites produced when summarizing or compacting a **Conversation**, allowing exact historical reconstruction.
_Avoid_: History, log

**Micro-Compaction**:
Zero-model-cost in-place replacement of stale or superseded tool outputs with compact references while respecting prompt-cache boundaries.
_Avoid_: Pruning, truncation

**Spilled Artifact**:
An oversized tool output or compacted original block stored outside the active prompt window and retrievable on demand.
_Avoid_: Blob, cache file

**Artifact Archive**:
The read-only lookup boundary over committed **Compaction History** records and **Spilled Artifact** payloads used by recall, media resolution, and reference verification without write authority.
_Avoid_: History repository, blob cache

**System Reminder**:
A delta-only synthetic runtime notice injected ahead of a model round to reflect mode changes, discovered instructions, or budget warnings.
_Avoid_: Notice, system message

**Media Vault**:
Content-addressed storage and validation for binary images attached to user prompts or returned by **Managed Tool** calls.
_Avoid_: Attachment store, image cache
