# Hexagonal Ports for Storage, Tool Progress, and Collaboration

Domain crates (`tars-kernel`, `tars-governance`, `tars-context`, `tars-execution`) define thin trait ports—`ToolProgressPort`, `EffectiveModelReader`, `ArtifactArchiveReader`/`CompactionHistoryStore`, `MediaBlobRepository`, `FolderTrustStore`/`WorkspaceArtifactTrustStore`/`CommandRulesRepository`, and `CollaborationBackend`—implemented by `tars-store-sqlite`, `tars-config`, `tars-execution`, and `tars-app`. This inverts compile-time dependencies so pure domain logic never depends on SQLite, TOML parsers, or the multi-agent coordinator.

## Considered Options

- **Let domain crates depend directly on `tars-store-sqlite` and `tars-config`**: Eliminates trait definitions, but pulls `rusqlite` and `toml` into domain layers and blocks testing domain rules without a database or filesystem adapter.
- **Move all persistence and cross-agent dispatch into `tars-app`**: Avoids traits, but turns the application crate back into a 60k-line monolith mixing domain invariants with coordination glue.

## Consequences

- `rusqlite` exists solely in `tars-store-sqlite`, and `toml` exists solely in `tars-config`.
- Each port currently has one production implementation and is kept minimal (no generic repository framework) to avoid speculative abstraction overhead.
- Read-only archive lookup (`ArtifactArchiveReader`) is separated from compaction history mutation (`CompactionHistoryStore`), keeping in-memory `Context` block-replacement edits inside `tars-context` while narrowing `MediaVault`, `RecallTool`, and material repair to read-only access.
- `tars-app` acts as the composition root wiring concrete adapters into domain services when opening or assembling a session.
