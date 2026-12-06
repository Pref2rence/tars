# AGENTS.md — TARS

TARS is a local-first AI agent in Rust (single `tars` binary on `causa`), shipped as an end-user application—never a public Rust SDK (`publish = false`).

`CLAUDE.md` symlinks to this file; edit `AGENTS.md` only. When present locally, read `AGENTS.local.md` and `.agents/pipelines/WORKFLOW.md`; never track or link local-only paths (`.agents/`, `scripts/`, `AGENTS.local.md`, `.tars/`).

## Judgment and Boundaries

- **Safety first**: prioritize reliable persistent sessions, fail-closed workspace/sandbox boundaries, predictable permissions, and clean error/save recovery.
- **TARS vs. Causa**: TARS owns sessions, persistence, assembly, tools, sandboxing, permissions, compaction, and UI; Causa owns material contracts and single-run execution. Fix general runtime/protocol bugs upstream in Causa; never copy Causa or use path/git deps without explicit user approval.
- **Config & secrets**: TOML supplies new-session defaults; CLI overrides defaults; reopening always uses the saved `SessionDefinition`. Keep secrets out of `config.toml` and SQLite (`0600` `credentials.toml` or explicit `api_key_env`), and never auto-rewrite global config silently.
- **Evidence & commits**: test with local deterministic fixtures (no live credentials) and `cfg`-gate platform tests; never claim platform/runtime guarantees without observable verification. Use Conventional Commits (one logical change each), explain new deps or MSRV bumps, and keep user docs aligned on behavior changes.

## Read by Task

| Need | Read |
| --- | --- |
| Quick start, installs, platform matrix | [README.md](README.md) |
| Doc index & local checks | [docs/README.md](docs/README.md) |
| CLI, config, tools, TUI | [cli](docs/cli.md), [configuration](docs/configuration.md), [workspace-tools](docs/workspace-tools.md), [tui](docs/tui.md) |
| Sessions, repair, domain glossary & ADRs | [session-lifecycle](docs/session-lifecycle.md), [session-continuation](docs/session-continuation.md), [GLOSSARY-MAP.md](GLOSSARY-MAP.md), [ADRs](docs/adr/0001-pure-ddd-multi-crate-topology.md) |

## Verification

Mechanical architecture, lint, layout, and doc rules are enforced by [.github/scripts/check-workspace.py](.github/scripts/check-workspace.py) and [ci.yml](.github/workflows/ci.yml). Default to scoped checks (`--mode workspace` only for root/kernel changes, pre-merge to `main`, or releases):

```sh
python3 .github/scripts/check-workspace.py              # static invariants & doc links
python3 .github/scripts/scoped-test.py                 # changed crate(s) only (docs skip Cargo)
python3 .github/scripts/scoped-test.py --mode affected # pre-commit reverse-dep closure
```
