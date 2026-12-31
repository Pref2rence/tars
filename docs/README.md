# TARS Documentation

This directory holds user contracts, security invariants, and architecture decisions for TARS. See [../README.md](../README.md) for installation and quick start.

## Documentation map

- [CLI reference](cli.md) — headless `-p`, transient `run`, `session`, `auth`, `mcp`, `trust`, `tools`, `doctor`, and exit codes.
- [Configuration](configuration.md) — precedence, `0600` `credentials.toml`, prelude/skills/commands, compaction, `run_code`, `rg`, and `mcp.json` (see [config.example.toml](../config.example.toml) and [mcp.example.json](../mcp.example.json)).
- [Workspace tools](workspace-tools.md) — permission modes, read-before-write, command rules, OS sandboxing, `run_code`, subagents, `ask_user`, and trust boundaries.
- [Terminal interface (TUI)](tui.md) — startup folder trust, `/provider` & `/model`, keybindings, `/diff` & `/rewind`, `/mcp`, `/agents`, and recovery.
- [Session lifecycle](session-lifecycle.md) — frozen definitions vs. runtime overrides, SQLite WAL & locking, multi-agent convergence, usage rules, and durability limits.
- [Interrupted-session repair](session-continuation.md) — handling unpaired tool calls, side-effect cautions, auto-repair tiers, `F7` / `/repair`, and `tars session repair`.
- [Releasing TARS](releasing.md) — SemVer tag rules, pre-release workflow (`--prerelease --latest=false`), stable releases, and dry-run verification.
- [GLOSSARY-MAP.md](../GLOSSARY-MAP.md) & ADRs ([0001](adr/0001-pure-ddd-multi-crate-topology.md), [0002](adr/0002-hexagonal-ports-for-storage-and-collaboration.md), [0003](adr/0003-turn-engine-detached-from-session-aggregate.md)) — bounded contexts and structural decisions.

## Local checks

Default verification runs change-scoped checks via [.github/scripts/check-workspace.py](../.github/scripts/check-workspace.py) and [.github/scripts/scoped-test.py](../.github/scripts/scoped-test.py):

```sh
# Fast workspace invariants (intra-crate DAGs, TUI 4-layer DAG, 5-ring isolation,
# #[deny(unsafe_code)]/missing_docs, no mod.rs, <900L prod files, doc link checks)
python3 .github/scripts/check-workspace.py --self-test

# Incremental loop: changed crate(s) only (--narrow filters CLI/test targets; doc edits skip Cargo)
python3 .github/scripts/scoped-test.py --narrow

# Pre-commit / PR check: fmt, clippy, doc, and test over reverse-dependency closure
python3 .github/scripts/scoped-test.py --mode affected

# Full workspace gate (also triggered automatically by Cargo.toml / Cargo.lock / kernel edits and main CI)
python3 .github/scripts/scoped-test.py --mode workspace

# Security/license audit, release/dist builds, and installer syntax
cargo deny check
cargo build --locked --profile dist --bin tars
sh -n install.sh
```

## Platform and CI coverage

Tests use deterministic local fixtures (HTTP, scripted models, local HTTPS release fixture for `install.sh`, and temporary workspaces) with zero live model credentials. Platform-specific tests are gated with `cfg`:

- **Linux (`ubuntu-latest`) & macOS (`macos-latest`)**: verified in [CI](../.github/workflows/ci.yml). On Rust pull requests, Linux runs formatting, `clippy`, `doc`, and scoped tests (with Bubblewrap `bwrap` + `seccomp-BPF` when sandbox-using crates are affected), while macOS runs Seatbelt/macOS-specific crates (`tars-sandbox`, `tars-tools`, `tars-tui`) only when touched. On Rust pushes to `main`, both platforms run the full workspace; `benchmark/**` changes run the offline Python `benchmark/tests` suite without rebuilding Rust, while docs-only and `website/**` changes skip Rust CI jobs.
- **Windows (`windows-latest`)**: verified in [CI](../.github/workflows/ci.yml) for core runtime, CLI, TUI, and native workspace file tools (including safe-Rust reparse-point/junction guards); `tars-sandbox` designates Microsoft Execution Containers (`mxc-sdk`, `ProcessContainer` / PSEC, Windows 11 24H2 / Server 2025 build 26100+) as the Windows backend and fails closed where PSEC or native `FileSystemDeny` is unavailable. Pinned Windows `x86_64` `ripgrep` 15.2.0 `.zip` assets, safe zip extraction, `search_text` Windows env forwarding, PowerShell `run_command` launcher wiring (`pwsh.exe` → `powershell.exe` + MXC `MergedPipes`), and `x86_64-pc-windows-msvc` `.zip` release packaging / `install.ps1` / `tars update` support are wired; `mxc-sdk` runtime verification requires a Windows build 26100+ runner.
