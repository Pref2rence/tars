#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import shlex
import subprocess
import sys
from pathlib import Path
from typing import Any

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from _workspace import collect_crate_deps, load_workspace_members, repo_root  # noqa: E402

GLOBAL_TRIGGER_EXACT = {
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "deny.toml",
    ".github/workflows/ci.yml",
    ".github/scripts/scoped-test.py",
}
GLOBAL_TRIGGER_PREFIXES = ("crates/kernel/",)
BENCHMARK_TRIGGER_PREFIXES = ("benchmark/",)
BWRAP_CRATES = {"tars-sandbox", "tars-tools", "tars-app", "tars-tui", "tars-cli"}
MACOS_PR_CRATES = {"tars-sandbox", "tars-tools", "tars-tui"}
WINDOWS_PR_CRATES = {
    "tars-sandbox",
    "tars-config",
    "tars-store-sqlite",
    "tars-tools",
    "tars-tui",
    "tars-cli",
}


def detect_changed_files(root: Path, base: str | None) -> list[str]:
    if base:
        out = subprocess.check_output(
            ["git", "-C", str(root), "diff", "--name-only", f"{base}...HEAD"],
            text=True,
        )
        return sorted({line.strip() for line in out.splitlines() if line.strip()})

    status = subprocess.check_output(
        ["git", "-C", str(root), "status", "--porcelain"],
        text=True,
    )
    files: set[str] = set()
    for line in status.splitlines():
        if not line.strip():
            continue
        path_part = line[3:]
        if " -> " in path_part:
            path_part = path_part.split(" -> ", 1)[1]
        path_part = path_part.strip().strip('"')
        if path_part.startswith("docs/design/"):
            continue
        p = root / path_part
        if p.is_dir():
            for child in p.rglob("*"):
                if child.is_file():
                    files.add(child.relative_to(root).as_posix())
        else:
            files.add(path_part)
    if files:
        return sorted(files)

    # Clean working tree: inspect HEAD~1..HEAD when available
    has_parent = (
        subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--verify", "HEAD~1"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        ).returncode
        == 0
    )
    if has_parent:
        out = subprocess.check_output(
            ["git", "-C", str(root), "diff", "--name-only", "HEAD~1..HEAD"],
            text=True,
        )
        return sorted({line.strip() for line in out.splitlines() if line.strip()})
    return []


def compute_plan(
    root: Path,
    changed_files: list[str],
    mode: str,
    narrow: bool,
    force_workspace: bool,
    skip_non_rust: bool = False,
    has_benchmark_suite: bool | None = None,
) -> dict[str, Any]:
    if has_benchmark_suite is None:
        has_benchmark_suite = (root / "benchmark" / "tests").is_dir()
    members = load_workspace_members(root)
    all_names = {m["name"] for m in members}
    dir_to_member = {m["rel_dir"]: m for m in members}
    name_to_member = {m["name"]: m for m in members}

    # Reverse adjacency for all dependency edges (dependencies + dev-dependencies)
    rev_graph: dict[str, set[str]] = {n: set() for n in all_names}
    for m in members:
        deps = collect_crate_deps(m["manifest"], include_dev=True) & all_names
        for dep in deps:
            rev_graph[dep].add(m["name"])

    direct_crates: set[str] = set()
    global_trigger = force_workspace or (mode == "workspace" and not skip_non_rust)
    cargo_manifest_or_deny_changed = False
    benchmark_changed = False

    for f in changed_files:
        if f in GLOBAL_TRIGGER_EXACT or f.startswith(GLOBAL_TRIGGER_PREFIXES):
            global_trigger = True
        if f == "benchmark" or f.startswith(BENCHMARK_TRIGGER_PREFIXES):
            benchmark_changed = True
        if f.endswith("Cargo.toml") or f in ("Cargo.lock", "deny.toml"):
            cargo_manifest_or_deny_changed = True
        for rel_dir, member in dir_to_member.items():
            if f == rel_dir or f.startswith(rel_dir + "/"):
                direct_crates.add(member["name"])
                break

    if mode == "workspace" and skip_non_rust and not force_workspace:
        if global_trigger or cargo_manifest_or_deny_changed or direct_crates:
            global_trigger = True

    if global_trigger:
        affected_crates = sorted(all_names)
        run_rust = True
        full_workspace = True
    else:
        if mode == "direct":
            affected_crates = sorted(direct_crates)
        else:
            seen = set(direct_crates)
            stack = list(direct_crates)
            while stack:
                cur = stack.pop()
                for nxt in rev_graph.get(cur, set()):
                    if nxt not in seen:
                        seen.add(nxt)
                        stack.append(nxt)
            affected_crates = sorted(seen)
        run_rust = len(affected_crates) > 0
        full_workspace = len(affected_crates) == len(all_names) and run_rust

    scope_flags = (
        "--workspace"
        if full_workspace
        else " ".join(f"-p {name}" for name in affected_crates)
    )

    # Optional sub-target narrowing in direct mode
    narrowed_targets: dict[str, list[str]] = {}
    if run_rust and mode == "direct" and narrow and not global_trigger:
        for crate_name in affected_crates:
            member = name_to_member[crate_name]
            rel_dir = member["rel_dir"]
            crate_files = [f for f in changed_files if f.startswith(rel_dir + "/")]
            if not crate_files:
                continue
            test_dir = member["dir"] / "tests"
            available_tests = (
                (
                    {p.stem for p in test_dir.glob("*.rs")}
                    | {p.parent.name for p in test_dir.glob("*/main.rs")}
                )
                if test_dir.is_dir()
                else set()
            )
            only_tests = all(f.startswith(f"{rel_dir}/tests/") for f in crate_files)
            if only_tests:
                targets: list[str] = []
                seen_targets: set[str] = set()
                prefix = f"{rel_dir}/tests/"
                for f in crate_files:
                    rel_test = f[len(prefix):]
                    parts = Path(rel_test).parts
                    cand = parts[0] if len(parts) > 1 else Path(f).stem
                    if cand in available_tests and cand not in seen_targets:
                        seen_targets.add(cand)
                        targets.extend(["--test", cand])
                if targets:
                    narrowed_targets[crate_name] = targets
                continue

            if crate_name == "tars-cli" and all(
                f.startswith(f"{rel_dir}/src/cli/") for f in crate_files
            ):
                targets = ["--bins"]
                seen_targets = set()
                for f in crate_files:
                    stem = Path(f).stem
                    for cand in (f"cli_{stem}", f"{stem}_cli", stem):
                        if cand in available_tests and cand not in seen_targets:
                            seen_targets.add(cand)
                            targets.extend(["--test", cand])
                if not seen_targets and "integration" in available_tests:
                    targets.extend(["--test", "integration"])
                narrowed_targets[crate_name] = targets

    run_cli_smoke = full_workspace or ("tars-cli" in affected_crates)
    run_bwrap = full_workspace or bool(set(affected_crates) & BWRAP_CRATES)
    run_deny = full_workspace or cargo_manifest_or_deny_changed
    run_benchmark_tests = has_benchmark_suite and (
        benchmark_changed
        or force_workspace
        or (mode == "workspace" and not skip_non_rust)
    )

    if full_workspace:
        run_macos = True
        macos_scope_flags = "--workspace"
        run_macos_cli_smoke = True
        run_windows = True
        windows_scope_flags = "--workspace"
        run_windows_cli_smoke = True
    elif run_rust:
        macos_crates = sorted(
            (direct_crates & MACOS_PR_CRATES)
            | ({"tars-tools"} if "tars-sandbox" in direct_crates else set())
        )
        run_macos = len(macos_crates) > 0
        macos_scope_flags = " ".join(f"-p {name}" for name in macos_crates)
        run_macos_cli_smoke = False
        windows_crates = sorted(
            (direct_crates & WINDOWS_PR_CRATES)
            | ({"tars-tools"} if "tars-sandbox" in direct_crates else set())
        )
        run_windows = len(windows_crates) > 0
        windows_scope_flags = " ".join(f"-p {name}" for name in windows_crates)
        run_windows_cli_smoke = "tars-cli" in windows_crates
    else:
        run_macos = False
        macos_scope_flags = ""
        run_macos_cli_smoke = False
        run_windows = False
        windows_scope_flags = ""
        run_windows_cli_smoke = False

    return {
        "mode": mode,
        "changed_files": changed_files,
        "direct_crates": sorted(direct_crates),
        "affected_crates": affected_crates,
        "run_rust": run_rust,
        "full_workspace": full_workspace,
        "scope_flags": scope_flags,
        "narrowed_targets": narrowed_targets,
        "run_cli_smoke": run_cli_smoke,
        "run_bwrap": run_bwrap,
        "run_deny": run_deny,
        "run_benchmark_tests": run_benchmark_tests,
        "run_macos": run_macos,
        "macos_scope_flags": macos_scope_flags,
        "run_macos_cli_smoke": run_macos_cli_smoke,
        "run_windows": run_windows,
        "windows_scope_flags": windows_scope_flags,
        "run_windows_cli_smoke": run_windows_cli_smoke,
    }


def build_commands(plan: dict[str, Any]) -> list[list[str]]:
    cmds: list[list[str]] = [[sys.executable, str(SCRIPT_DIR / "check-workspace.py")]]
    if plan["run_rust"]:
        scope_args = ["--workspace"] if plan["full_workspace"] else [
            arg for p in plan["affected_crates"] for arg in ("-p", p)
        ]

        if plan["mode"] in ("affected", "workspace"):
            cmds.append(["cargo", "fmt", "--all", "--check"])

        cmds.append(
            ["cargo", "clippy", *scope_args, "--locked", "--all-targets", "--", "-D", "warnings"]
        )

        if plan["mode"] in ("affected", "workspace"):
            cmds.append(
                ["cargo", "doc", *scope_args, "--locked", "--no-deps"]
            )

        narrowed: dict[str, list[str]] = plan.get("narrowed_targets", {})
        if plan["mode"] == "direct" and narrowed:
            other = [p for p in plan["affected_crates"] if p not in narrowed]
            if other:
                other_args = [arg for p in other for arg in ("-p", p)]
                cmds.append(["cargo", "test", *other_args, "--locked"])
            for crate_name, t_args in sorted(narrowed.items()):
                cmds.append(["cargo", "test", "-p", crate_name, *t_args, "--locked"])
        else:
            cmds.append(["cargo", "test", *scope_args, "--locked"])

    if plan.get("run_benchmark_tests"):
        cmds.append(
            [
                sys.executable,
                "-m",
                "unittest",
                "discover",
                "-s",
                "benchmark/tests",
                "-t",
                "benchmark",
            ]
        )

    return cmds


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Run or plan change-scoped Cargo checks.")
    parser.add_argument(
        "--mode",
        choices=("direct", "affected", "workspace"),
        default="direct",
        help="direct=changed crates only; affected=reverse dep closure; workspace=all crates",
    )
    parser.add_argument(
        "--narrow",
        action="store_true",
        help="in direct mode, narrow CLI/integration-test targets for edited files",
    )
    parser.add_argument("--base", help="git base ref to diff against HEAD")
    parser.add_argument("--files", nargs="+", help="explicit changed file paths (relative to repo root)")
    parser.add_argument("--dry-run", action="store_true", help="print plan and commands without running")
    parser.add_argument("--ci-plan", action="store_true", help="print JSON CI plan without running Cargo")
    parser.add_argument("--force-workspace", action="store_true", help="force full workspace scope")
    parser.add_argument(
        "--skip-non-rust",
        action="store_true",
        help="in workspace mode without --force-workspace, skip Cargo if changed files do not touch Rust/CI/manifests",
    )
    parser.add_argument("--github-output", help="write GitHub Actions outputs to this file")
    parser.add_argument("--self-test", action="store_true", help="verify scoped routing invariants")
    args = parser.parse_args(argv)

    root = repo_root()
    if args.self_test:
        p_bench = compute_plan(root, ["benchmark/runner/stats.py"], "affected", False, False, False, True)
        assert not p_bench["run_rust"] and p_bench["run_benchmark_tests"], p_bench
        p_push_bench = compute_plan(root, ["benchmark/tests/test_phase1_perf.py"], "workspace", False, False, True, True)
        assert not p_push_bench["run_rust"] and p_push_bench["run_benchmark_tests"], p_push_bench
        p_rust_pr = compute_plan(root, ["crates/domain/context/src/lib.rs"], "affected", False, False, False, True)
        assert p_rust_pr["run_rust"] and not p_rust_pr["run_benchmark_tests"], p_rust_pr
        p_push_rust = compute_plan(root, ["crates/domain/context/src/lib.rs"], "workspace", False, False, True, True)
        assert p_push_rust["run_rust"] and not p_push_rust["run_benchmark_tests"], p_push_rust
        p_docs = compute_plan(root, ["docs/README.md"], "workspace", False, False, True, True)
        assert not p_docs["run_rust"] and not p_docs["run_benchmark_tests"], p_docs
        p_full = compute_plan(root, ["docs/README.md"], "workspace", False, True, False, True)
        assert p_full["run_rust"] and p_full["run_benchmark_tests"], p_full
        p_absent = compute_plan(root, ["docs/README.md"], "workspace", False, True, False, False)
        assert p_absent["run_rust"] and not p_absent["run_benchmark_tests"], p_absent
        print("scoped-test self-test OK.")
        return 0
    changed = sorted(args.files) if args.files is not None else detect_changed_files(root, args.base)
    plan = compute_plan(
        root,
        changed,
        args.mode,
        args.narrow,
        args.force_workspace,
        args.skip_non_rust,
    )
    commands = build_commands(plan)
    plan["commands"] = [" ".join(shlex.quote(tok) for tok in cmd) for cmd in commands]

    if args.github_output:
        out_path = Path(args.github_output)
        with out_path.open("a", encoding="utf-8") as fh:
            fh.write(f"run_rust={'true' if plan['run_rust'] else 'false'}\n")
            fh.write(f"full_workspace={'true' if plan['full_workspace'] else 'false'}\n")
            fh.write(f"scope_flags={plan['scope_flags']}\n")
            fh.write(f"run_cli_smoke={'true' if plan['run_cli_smoke'] else 'false'}\n")
            fh.write(f"run_bwrap={'true' if plan['run_bwrap'] else 'false'}\n")
            fh.write(f"run_deny={'true' if plan['run_deny'] else 'false'}\n")
            fh.write(f"run_benchmark_tests={'true' if plan['run_benchmark_tests'] else 'false'}\n")
            fh.write(f"run_macos={'true' if plan['run_macos'] else 'false'}\n")
            fh.write(f"macos_scope_flags={plan['macos_scope_flags']}\n")
            fh.write(f"run_macos_cli_smoke={'true' if plan['run_macos_cli_smoke'] else 'false'}\n")
            fh.write(f"run_windows={'true' if plan['run_windows'] else 'false'}\n")
            fh.write(f"windows_scope_flags={plan['windows_scope_flags']}\n")
            fh.write(f"run_windows_cli_smoke={'true' if plan['run_windows_cli_smoke'] else 'false'}\n")

    if args.ci_plan or args.dry_run:
        print(json.dumps(plan, indent=2))
        return 0

    for cmd in commands:
        env = None
        if len(cmd) >= 2 and cmd[0] == "cargo" and cmd[1] == "doc":
            import os

            env = os.environ.copy()
            env["RUSTDOCFLAGS"] = "-D warnings"
        print(f"+ {' '.join(shlex.quote(tok) for tok in cmd)}")
        res = subprocess.run(cmd, cwd=str(root), env=env)
        if res.returncode != 0:
            return res.returncode

    if not plan["run_rust"] and not plan["run_benchmark_tests"]:
        print("scoped-test: no Rust crates or benchmark tests affected; skipped test suites.")
    elif not plan["run_rust"]:
        print("scoped-test: no Rust crates affected; skipped Cargo build/clippy/test.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
