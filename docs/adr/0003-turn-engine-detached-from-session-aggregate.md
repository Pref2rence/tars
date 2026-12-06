# TurnEngine Detached from the Multi-Agent Session Aggregate

The single-agent turn executor (`TurnEngine`, formerly `session::Session`) no longer holds service-locator fields for MCP runtimes, sandbox command runtimes, workspace tools, skill registries, runtime model slots, usage trackers, or compaction runtimes. Those assembled subsystem handles belong to `AgentUnit` in `tars-app`, while `TurnEngine` owns only single-agent `Context` progression, work admission/deduplication, Causa `TurnRunner` supervision, and usage counting.

## Considered Options

- **Keep subsystem `Arc` handles on `session::Session`**: Convenient for callers holding only a `Session` handle, but created seven mutual dependency cycles between `session` and `tools`, `skills`, `permission`, `compact`, `assembly`, and `usage`, and blurred the lifecycle of a root `TurnEngine` (idle while child agents run) versus the multi-agent `Session`.

## Consequences

- `tars-execution` remains cleanly below `tars-tools`, `tars-extensions`, `tars-store-sqlite`, and `tars-app`.
- Single-agent turn execution can be tested with minimal mock gateways without assembling MCP servers, skills, or workspace tool runtimes.
- `AgentUnit` and `SessionCoordinator` in `tars-app` own the full lifecycle of assembled runtime capabilities per agent.
