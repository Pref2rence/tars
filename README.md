<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/tars-banner-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/tars-banner-light.svg">
    <img alt="TARS — Minimal mass. Maximum reach. Fast. Sandboxed. Native." src="docs/assets/tars-banner-light.svg" width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/Pref2rence/tars/releases"><img alt="Release" src="https://img.shields.io/github/v/release/Pref2rence/tars"></a>
  <a href="https://github.com/Pref2rence/tars/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/Pref2rence/tars/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/License-MIT-blue.svg"></a>
  <a href="rust-toolchain.toml"><img alt="Rust 1.96+" src="https://img.shields.io/badge/rust-1.96%2B-orange.svg"></a>
</p>

<p align="center">
  <a href="https://tars.inceptae.com">Website</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="docs/README.md">Docs</a>
</p>

**Lighter agent shapes your heavier ambition.**

TARS is a fast, lightweight AI agent written in Rust and shipped as a single native binary—no Node.js, Python, or Bun runtime required. Built on [`causa`](https://crates.io/crates/causa) (`0.3`), it starts instantly with minimal memory overhead, pairing a responsive terminal UI with a scriptable headless CLI, native OS sandboxing, and durable sessions out of the box. *(Early-stage development, `v0.3.3`.)*

## Highlights

- **Single native binary, minimal footprint:** Zero Node.js, Python, or Bun runtime—fast cold starts and low memory overhead.
- **Fail-closed OS sandboxing:** Enforces macOS Seatbelt and Linux Bubblewrap (`bwrap` + `seccomp-BPF`), permission modes, read-before-write guards, and an isolated `0600` credential store blocked inside the sandbox.
- **Durable sessions & rewind:** Embedded SQLite WAL with advisory file locks, interrupted-turn crash repair, and turn-level `/diff` and `/rewind` checkpoints.
- **Long-horizon context & tool batching:** Automatic output spilling, zero-LLM micro-compaction, summary chains, prompt caching, and an opt-in QuickJS sandbox (`run_code`) to batch read-only tool calls in one turn.
- **Multi-protocol, multimodal & multi-agent:** OpenAI, Anthropic, and custom endpoints, image inputs, MCP servers, and scoped sub-agents.

## How TARS compares

| Dimension | TARS | Typical TS / Python CLI Agents |
| --- | --- | --- |
| **Binary & Memory** | Compact native Rust binary; zero VM/GC runtime overhead | Requires Node.js, Bun, or Python runtime + packages |
| **Sandboxing** | Native macOS Seatbelt & Linux `bwrap` + `seccomp-BPF` (fail-closed) | Often optional, container-only, or host-shell by default |
| **Credentials** | Isolated `0600` store (sandbox-blocked; explicit CI env opt-in) | Reads ambient shell environment variables by default |
| **Persistence** | Embedded SQLite WAL, file locks, crash repair & `/rewind` | Flat JSON/JSONL logs; limited repair or file rollback |
| **Tool Batching** | Opt-in QuickJS `run_code` for multi-tool read workflows | One model round-trip per tool batch |

## Quick start

### 1. Install

**Prebuilt binary (macOS & Linux):**

```sh
curl -fsSL https://tars.inceptae.com/install.sh | sh
```

**Prebuilt binary (Windows x86_64, PowerShell):**

```powershell
irm https://tars.inceptae.com/install.ps1 | iex
```

Upgrade an existing installation in place with `tars update` (add `--yes` to skip the interactive confirmation prompt).

<details>
<summary>Custom install directory, supported targets &amp; verification</summary>

Pass flags after `sh -s --` on Unix (installs into `~/.local/bin` by default without editing shell rc files, verifying `SHA256SUMS.txt` automatically):

```sh
curl -fsSL https://tars.inceptae.com/install.sh | sh -s -- --version v0.3.3 --install-dir ~/.local/bin
```

On Windows, `install.ps1` installs into `%LOCALAPPDATA%\Programs\tars\bin` and adds that directory to the user `Path` via `[Environment]::SetEnvironmentVariable` (pass `-NoModifyPath` or set `$env:TARS_NO_MODIFY_PATH=1` to skip; override version or directory via `$env:TARS_VERSION` / `$env:TARS_INSTALL_DIR`).

Supported targets:
- **macOS:** `aarch64-apple-darwin`, `x86_64-apple-darwin` (not yet Apple Developer ID signed or notarized)
- **Linux:** `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` (`glibc >= 2.35`, built on `ubuntu:22.04`)
- **Windows:** `x86_64-pc-windows-msvc` (`.zip`, not yet Authenticode signed)

Manual verification:

```sh
shasum -a 256 -c SHA256SUMS.txt --ignore-missing   # macOS (use sha256sum on Linux)
gh attestation verify tars-v0.3.3-<target>.tar.gz --repo Pref2rence/tars
```

</details>

**Or build from source** (requires Rust `1.96.0` per [rust-toolchain.toml](rust-toolchain.toml)):

```sh
cargo build --locked --profile dist --bin tars
# Output: ./target/dist/tars
```

### 2. Configure a provider & credential

TARS does not read shell `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` variables implicitly. Save a key via CLI—or run `/provider` inside the TUI:

```sh
tars auth set openai-responses
```

For CI or headless automation, pass `--api-key-env <VAR>` explicitly (or set `api_key_env` in `config.toml`).

### 3. Run

**Interactive TUI:**

```sh
tars                        # Trust workspace prompt, then opens a session or /provider
tars --workspace /path/repo # Launch bound to a specific workspace
tars -c                     # Continue the most recent session
tars -r                     # Open the session picker (or pass an ID/prefix)
```

Use `/provider` for presets, `/model` to switch models in place, `@` for files, `!`/`!!` for shell commands, `/diff` & `/rewind` for checkpoints, and `?` for shortcuts. See the **[TUI guide](docs/tui.md)**.

**Headless & scripted CLI:**

```sh
tars -p --profile fast "Summarize this repository"
git diff | tars -p --profile fast --stream "Review these changes"
tars -p -c "Follow up on the previous turn"
tars doctor --json
```

See the **[CLI reference](docs/cli.md)** for `tars -p`, `run`, `session`, `auth`, `mcp`, `trust`, `tools`, `doctor`, `completions`, and `update`.

> [!NOTE]
> `search_text` uses external `rg` (ripgrep >= 14), never downloaded silently. Check or install the verified binary via `tars tools status` and `tars tools install rg`.

## Benchmarks

Evaluated with **[`Pref2rence/tars-bench`](https://github.com/Pref2rence/tars-bench)** (`tars 0.3.2` `dist` build on Apple M3 Pro, macOS arm64):

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/benchmark-footprint-dark.png">
  <img alt="TARS v0.3.2 Memory Footprint and Cold-Start Latency" src="docs/assets/benchmark-footprint-light.png">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/benchmark-scaling-dark.png">
  <img alt="TARS v0.3.2 Long-Session Resume and Concurrent Subagent Scaling" src="docs/assets/benchmark-scaling-light.png">
</picture>

See [`tars-bench`](https://github.com/Pref2rence/tars-bench) for full methodology, monorepo search (`BM03`), long-horizon compaction/cache economics (`BM04`–`BM06`), multi-agent orchestration (`BM08`), and Terminal-Bench 4.1 Harbor integration (`BM07`).

## Platform support & status

| Capability | macOS | Linux | Windows |
| --- | --- | --- | --- |
| Core runtime, CLI & TUI (`tars`), sessions, MCP | Verified in CI | Verified in CI | Verified in CI |
| Workspace file tools (`list`, `read`, `find`, `write`, `edit`) | Supported | Supported | Supported |
| Sandboxed `run_command` & `search_text` | Seatbelt | `bwrap` + `seccomp-BPF` (needs userns) | MXC (`mxc-sdk`, Win11 24H2+ PSEC; fail-closed otherwise) |

## Documentation

- **[TUI guide](docs/tui.md)** — Interactive shortcuts, `/provider`, `/model`, `/diff`, and `/rewind`
- **[CLI reference](docs/cli.md)** — Headless mode (`-p`), subcommands, and scripting
- **[Configuration](docs/configuration.md)** — `config.toml`, profiles, credentials, and MCP setup
- **[Workspace tools & sandbox](docs/workspace-tools.md)** — Seatbelt / `bwrap` boundaries and `run_code`
- **[Session lifecycle](docs/session-lifecycle.md)** — SQLite WAL persistence, locking, and crash repair

## Contributing

See [AGENTS.md](AGENTS.md) and [Local checks](docs/README.md#local-checks) for conventions and verification commands.

## License

Released under the [MIT license](LICENSE). Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project shall be licensed under the MIT license, without any additional terms or conditions.
