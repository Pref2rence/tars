# Pure DDD Multi-Crate Workspace Topology

TARS replaces its original 4-crate layout (`core`, `sandbox`, `tui`, `cli`) with a five-ring, 13-crate Domain-Driven Design workspace (`kernel`, `domain/*`, `infra/*`, `application/app`, `interfaces/*`). Because Cargo forbids cyclic dependencies between workspace packages, splitting bounded contexts and infrastructure adapters into separate crates enforces unidirectional layering at compile time and isolates heavy dependencies (`rusqlite`, `rquickjs`, `toml`, `reqwest`, `ratatui`) from pure domain logic.

## Considered Options

- **Keep 4 crates with convention-based module boundaries**: Zero Cargo manifest churn, but previously allowed 21 of 28 modules inside `tars-core` to collapse into one strongly connected component and let `rusqlite` leak into `compact` and `doctor`.
- **External CI script only without crate splits**: Catches cycles out-of-band, but fails to isolate transitive compile-time dependencies (`tokio`, `rusqlite`, `rquickjs`) or prevent domain crates from reaching into storage and HTTP clients.

## Consequences

- Domain crates (`tars-kernel`, `tars-governance`, `tars-catalog`, `tars-execution`, `tars-context`) compile without SQLite, HTTP, JavaScript engines, or terminal UI dependencies.
- Workspace `Cargo.toml` uses `causa` with `default-features = false` so `tars-kernel` only links `causa-kernel` and `causa-protocol`, while higher crates opt into `runtime`, `providers`, and `extensions`.
- All crates remain `publish = false`, preserving TARS's single-binary application delivery model.
