#!/usr/bin/env python3
from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from _workspace import collect_crate_deps, load_toml, load_workspace_members, repo_root  # noqa: E402

Graph = dict[str, set[str]]

TUI_LAYER_MAP: dict[str, int] = {
    "theme": 0,
    "text": 0,
    "options": 0,
    "terminal": 0,
    "markdown": 1,
    "transcript": 1,
    "input": 1,
    "preview": 1,
    "app": 2,
    "render": 3,
    "runner": 4,
}

RING_0 = {"tars-kernel"}
RING_1 = {"tars-catalog", "tars-governance", "tars-execution", "tars-context"}
RING_2 = {
    "tars-sandbox",
    "tars-config",
    "tars-tools",
    "tars-store-sqlite",
    "tars-extensions",
}
RING_3 = {"tars-app"}
RING_4 = {"tars-tui", "tars-cli"}
ALL_RING_CRATES = RING_0 | RING_1 | RING_2 | RING_3 | RING_4
INFRA_DEPS = {"rusqlite", "reqwest", "rquickjs", "toml", "ratatui", "crossterm"}

LOCAL_ONLY_LINK_TOKENS = (".agents/", "AGENTS.local.md", "/Users/")
FORBIDDEN_TRACKED_PREFIXES = (".agents/", "scripts/", ".tars/")
FORBIDDEN_TRACKED_EXACT = {"AGENTS.local.md"}


def strip_inline_comment(line: str) -> str:
    trimmed = line.lstrip()
    if trimmed.startswith("//"):
        return ""
    pos = line.find("//")
    if pos != -1:
        prefix = line[:pos]
        if '"' not in prefix:
            return prefix
    return line


def extract_targets(line: str, prefix: str) -> list[str]:
    out: list[str] = []
    rest = line
    while True:
        idx = rest.find(prefix)
        if idx == -1:
            break
        if idx > 0 and (rest[idx - 1].isalnum() or rest[idx - 1] == "_"):
            rest = rest[idx + len(prefix) :]
            continue
        after = rest[idx + len(prefix) :]
        end = 0
        while end < len(after) and (after[end].isalnum() or after[end] == "_"):
            end += 1
        if end > 0:
            out.append(after[:end])
            rest = after[end:]
        else:
            rest = after
    return out


def split_inline_test_bound(lines: list[str]) -> int:
    for idx in range(len(lines) - 1):
        if lines[idx].strip() == "#[cfg(test)]" and lines[idx + 1].lstrip().startswith("mod tests {"):
            return idx
    return len(lines)


def build_module_graph(base_dir: Path, prefixes: tuple[str, ...]) -> Graph:
    graph: Graph = {}
    for path in sorted(base_dir.rglob("*.rs")):
        rel = path.relative_to(base_dir)
        rel_str = rel.as_posix()
        file_name = path.name
        if (
            rel_str in ("lib.rs", "main.rs")
            or "/tests/" in rel_str
            or rel_str.startswith("tests/")
            or file_name == "tests.rs"
            or file_name.endswith("_tests.rs")
        ):
            continue
        top_module = rel.parts[0]
        if top_module.endswith(".rs"):
            top_module = top_module[:-3]
        lines = path.read_text(encoding="utf-8").splitlines()
        prod_end = split_inline_test_bound(lines)
        edges = graph.setdefault(top_module, set())
        for line in lines[:prod_end]:
            code = strip_inline_comment(line)
            for prefix in prefixes:
                for target in extract_targets(code, prefix):
                    if target != top_module:
                        edges.add(target)
    return graph


def find_mutual_pairs(graph: Graph) -> set[tuple[str, str]]:
    pairs: set[tuple[str, str]] = set()
    for src, targets in graph.items():
        for dst in targets:
            if src < dst and src in graph.get(dst, set()):
                pairs.add((src, dst))
    return pairs


def tarjan_sccs(graph: Graph) -> list[list[str]]:
    index = 0
    indices: dict[str, int] = {}
    lowlink: dict[str, int] = {}
    stack: list[str] = []
    on_stack: set[str] = set()
    sccs: list[list[str]] = []

    def strongconnect(v: str) -> None:
        nonlocal index
        v_idx = index
        indices[v] = v_idx
        lowlink[v] = v_idx
        index += 1
        stack.append(v)
        on_stack.add(v)

        for w in sorted(graph.get(v, set())):
            if w not in indices:
                strongconnect(w)
                if lowlink[w] < lowlink[v]:
                    lowlink[v] = lowlink[w]
            elif w in on_stack and indices[w] < lowlink[v]:
                lowlink[v] = indices[w]

        if lowlink[v] == indices[v]:
            scc: list[str] = []
            while stack:
                w = stack.pop()
                on_stack.remove(w)
                scc.append(w)
                if w == v:
                    break
            if len(scc) > 1:
                sccs.append(sorted(scc))

    nodes = sorted(set(graph.keys()).union(*graph.values()) if graph else set())
    for node in nodes:
        if node not in indices:
            strongconnect(node)
    sccs.sort()
    return sccs


def check_intra_crate_dags(root: Path, members: list[dict]) -> list[str]:
    errors: list[str] = []
    for member in members:
        name = member["name"]
        if name == "tars-cli":
            base_dir = member["dir"] / "src/cli"
            prefixes: tuple[str, ...] = ("crate::cli::", "super::")
        else:
            base_dir = member["dir"] / "src"
            prefixes = ("crate::",)
        graph = build_module_graph(base_dir, prefixes)
        pairs = find_mutual_pairs(graph)
        sccs = tarjan_sccs(graph)
        if pairs or sccs:
            errors.append(
                f"[dag] {name} has intra-crate module cycles: pairs={sorted(pairs)}, sccs={sccs}"
            )
    return errors


def check_tui_layers(root: Path, layer_map: dict[str, int] = TUI_LAYER_MAP) -> list[str]:
    tui_src = root / "crates/interfaces/tui/src"
    graph = build_module_graph(tui_src, ("crate::",))
    return validate_tui_layer_graph(graph, layer_map)


def validate_tui_layer_graph(
    graph: Graph, layer_map: dict[str, int] = TUI_LAYER_MAP
) -> list[str]:
    errors: list[str] = []
    for mod in sorted(graph.keys()):
        if mod not in layer_map:
            errors.append(f"[tui-layers] unknown top-level module {mod!r} in tars-tui")
    for src, targets in sorted(graph.items()):
        src_layer = layer_map.get(src)
        if src_layer is None:
            continue
        for dst in sorted(targets):
            dst_layer = layer_map.get(dst)
            if dst_layer is None:
                errors.append(
                    f"[tui-layers] edge {src} -> unknown module {dst!r} in tars-tui"
                )
            elif src_layer < dst_layer:
                errors.append(
                    f"[tui-layers] forbidden upward edge L{src_layer} {src} -> L{dst_layer} {dst}"
                )
    return errors


def check_ring_and_manifest_rules(root: Path, members: list[dict]) -> list[str]:
    errors: list[str] = []
    root_toml = load_toml(root / "Cargo.toml")

    ws_pkg = root_toml.get("workspace", {}).get("package", {})
    if ws_pkg.get("publish") is not False:
        errors.append("[manifest] root [workspace.package] must set publish = false")

    ws_lints = root_toml.get("workspace", {}).get("lints", {}).get("rust", {})
    if ws_lints.get("unsafe_code") != "deny":
        errors.append('[manifest] root [workspace.lints.rust] must set unsafe_code = "deny"')

    ws_deps = root_toml.get("workspace", {}).get("dependencies", {})
    causa_ws = ws_deps.get("causa")
    if not isinstance(causa_ws, dict) or "path" in causa_ws or "git" in causa_ws:
        errors.append("[causa] root workspace dependency causa must come from crates.io (no path/git)")

    if (root / "crates/causa").exists():
        errors.append("[causa] vendored crates/causa directory is forbidden")

    found_names = {m["name"] for m in members}
    if found_names != ALL_RING_CRATES:
        errors.append(
            f"[rings] workspace members {sorted(found_names)} != expected 13 crates {sorted(ALL_RING_CRATES)}"
        )

    for member in members:
        name = member["name"]
        m = member["manifest"]
        pkg = m.get("package", {})
        cdir: Path = member["dir"]

        pub = pkg.get("publish")
        if not (pub is False or (isinstance(pub, dict) and pub.get("workspace") is True)):
            errors.append(f"[manifest] {name} must inherit publish = false via workspace or literal")

        lints = m.get("lints", {})
        if not (isinstance(lints, dict) and lints.get("workspace") is True):
            errors.append(f"[manifest] {name} must set [lints] workspace = true")

        # Missing docs check on entry files (lib.rs / main.rs)
        entry_files = [p for p in (cdir / "src/lib.rs", cdir / "src/main.rs") if p.exists()]
        if not entry_files:
            errors.append(f"[manifest] {name} has neither src/lib.rs nor src/main.rs")
        for ep in entry_files:
            head = ep.read_text(encoding="utf-8")[:1500]
            if "#![deny(missing_docs)]" not in head and "#![forbid(missing_docs)]" not in head:
                errors.append(
                    f"[lints] {ep.relative_to(root)} must declare #![deny(missing_docs)]"
                )

        # Single binary entry point check
        has_bin_entry = (cdir / "src/main.rs").exists() or bool(m.get("bin"))
        if has_bin_entry and name != "tars-cli":
            errors.append(f"[rings] only tars-cli may define a binary entry point, found in {name}")

        # causa registry-only check per crate
        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            dep_map = m.get(section, {})
            if isinstance(dep_map, dict) and "causa" in dep_map:
                spec = dep_map["causa"]
                if isinstance(spec, dict) and ("path" in spec or "git" in spec):
                    errors.append(f"[causa] {name} [{section}] declares path/git for causa")

        prod_deps = collect_crate_deps(m, include_dev=False)
        internal_deps = prod_deps & ALL_RING_CRATES

        if name in RING_0:
            if internal_deps:
                errors.append(f"[rings] Ring 0 {name} cannot depend on internal crates: {sorted(internal_deps)}")
            if "tokio" in prod_deps:
                errors.append(f"[rings] Ring 0 {name} cannot depend on tokio")
            bad_infra = prod_deps & INFRA_DEPS
            if bad_infra:
                errors.append(f"[rings] Ring 0 {name} cannot depend on infra crates: {sorted(bad_infra)}")
        elif name in RING_1:
            disallowed = internal_deps - (RING_0 | RING_1)
            if disallowed:
                errors.append(f"[rings] Ring 1 {name} depends on higher ring(s): {sorted(disallowed)}")
            bad_infra = prod_deps & INFRA_DEPS
            if bad_infra:
                errors.append(f"[rings] Ring 1 {name} cannot depend on infra crates: {sorted(bad_infra)}")
        elif name == "tars-sandbox":
            if internal_deps:
                errors.append(f"[rings] tars-sandbox cannot depend on internal crates: {sorted(internal_deps)}")
            if "causa" in prod_deps:
                errors.append("[rings] tars-sandbox cannot depend on causa")
        elif name in RING_2:
            disallowed = internal_deps - (RING_0 | RING_1 | RING_2)
            if disallowed:
                errors.append(f"[rings] Ring 2 {name} depends on higher ring(s): {sorted(disallowed)}")
        elif name in RING_3:
            disallowed = internal_deps & RING_4
            if disallowed:
                errors.append(f"[rings] Ring 3 {name} cannot depend on Ring 4: {sorted(disallowed)}")
        elif name == "tars-tui":
            if "tars-cli" in internal_deps:
                errors.append("[rings] tars-tui cannot depend on tars-cli")

        # Infra crate exclusivity
        if "rusqlite" in prod_deps and name != "tars-store-sqlite":
            errors.append(f"[infra] rusqlite allowed only in tars-store-sqlite, found in {name}")
        if "toml" in prod_deps and name != "tars-config":
            errors.append(f"[infra] toml allowed only in tars-config, found in {name}")
        if "rquickjs" in prod_deps and name != "tars-extensions":
            errors.append(f"[infra] rquickjs allowed only in tars-extensions, found in {name}")
        for ui_dep in ("ratatui", "crossterm"):
            if ui_dep in prod_deps and name != "tars-tui":
                errors.append(f"[infra] {ui_dep} allowed only in tars-tui, found in {name}")
        if "reqwest" in prod_deps and name not in ("tars-config", "tars-tools"):
            errors.append(f"[infra] reqwest allowed only in Ring 2 (tars-config/tars-tools), found in {name}")

    return errors


def detect_cfg_test_submodules(root: Path, src_dir: Path) -> set[Path]:
    excluded: set[Path] = set()
    mod_decl_re = re.compile(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z0-9_]+)\s*;")
    for rs in sorted(src_dir.rglob("*.rs")):
        lines = rs.read_text(encoding="utf-8").splitlines()
        sub_base = rs.with_suffix("")
        for i, line in enumerate(lines):
            if line.strip() != "#[cfg(test)]":
                continue
            j = i + 1
            while j < len(lines):
                s = lines[j].strip()
                if s == "" or s.startswith("#[") or s.startswith("//"):
                    j += 1
                    continue
                break
            if j < len(lines):
                m = mod_decl_re.match(lines[j].strip())
                if m:
                    mod_name = m.group(1)
                    single = sub_base / f"{mod_name}.rs"
                    if single.exists():
                        excluded.add(single)
                    mod_dir = sub_base / mod_name
                    if mod_dir.is_dir():
                        for sub_rs in mod_dir.rglob("*.rs"):
                            excluded.add(sub_rs)
    return excluded


def check_source_layout(root: Path, members: list[dict], max_prod_lines: int = 900) -> list[str]:
    errors: list[str] = []
    for member in members:
        src_dir = member["dir"] / "src"
        for mod_rs in sorted(src_dir.rglob("mod.rs")):
            errors.append(f"[layout] forbidden mod.rs file: {mod_rs.relative_to(root)}")

        cfg_test_submods = detect_cfg_test_submodules(root, src_dir)
        for rs in sorted(src_dir.rglob("*.rs")):
            rel = rs.relative_to(src_dir).as_posix()
            name = rs.name
            if (
                "/tests/" in rel
                or rel.startswith("tests/")
                or name == "tests.rs"
                or name.endswith("_tests.rs")
                or rs in cfg_test_submods
            ):
                continue
            lines = rs.read_text(encoding="utf-8").splitlines()
            prod_lines = split_inline_test_bound(lines)
            if prod_lines >= max_prod_lines:
                errors.append(
                    f"[layout] production file {rs.relative_to(root)} has {prod_lines} lines (must be < {max_prod_lines})"
                )
    return errors


def github_slug(heading: str) -> str:
    # Strip markdown links [text](url) -> text, inline code backticks, HTML tags
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", heading)
    text = text.replace("`", "")
    text = re.sub(r"<[^>]+>", "", text)
    text = text.strip().lower()
    out: list[str] = []
    for ch in text:
        if ch.isalnum() or ch in ("_", "-"):
            out.append(ch)
        elif ch == " ":
            out.append("-")
        # Other punctuation / symbols are dropped (matching GitHub GFM heading slugs)
    return "".join(out)


def extract_headings_and_links(text: str) -> tuple[set[str], list[str]]:
    anchors: set[str] = set()
    counts: dict[str, int] = {}
    links: list[str] = []
    in_fence = False
    fence_char = ""
    fence_len = 0

    for line in text.splitlines():
        stripped = line.lstrip()
        fence_match = re.match(r"^(`{3,}|~{3,})", stripped)
        if fence_match:
            token = fence_match.group(1)
            if not in_fence:
                in_fence = True
                fence_char = token[0]
                fence_len = len(token)
                continue
            elif token[0] == fence_char and len(token) >= fence_len and stripped[len(token) :].strip() == "":
                in_fence = False
                continue
        if in_fence:
            continue

        h_match = re.match(r"^#{1,6}\s+(.+?)\s*#*\s*$", line)
        if h_match:
            base = github_slug(h_match.group(1))
            if base:
                n = counts.get(base, 0)
                counts[base] = n + 1
                anchors.add(base if n == 0 else f"{base}-{n}")

        # Strip inline code spans before scanning links so `[text](url)` examples in backticks are ignored
        no_code = re.sub(r"`[^`]*`", "", line)
        for m in re.finditer(r"!?\[[^\]]*\]\(([^)]+)\)", no_code):
            target = m.group(1).strip()
            if target.startswith("<") and target.endswith(">"):
                target = target[1:-1]
            # Strip optional markdown link title: path "title"
            if " " in target and not target.startswith(("http://", "https://")):
                target = target.split(" ", 1)[0]
            links.append(target)

    return anchors, links


def check_repo_and_doc_hygiene(root: Path) -> list[str]:
    errors: list[str] = []

    claude_md = root / "CLAUDE.md"
    if not claude_md.is_symlink():
        errors.append("[hygiene] CLAUDE.md must be a symlink to AGENTS.md")
    else:
        target = os.readlink(claude_md)
        if target != "AGENTS.md":
            errors.append(f"[hygiene] CLAUDE.md symlink target must be AGENTS.md, found {target!r}")

    tracked_raw = subprocess.check_output(
        ["git", "-C", str(root), "ls-files"], text=True
    ).splitlines()
    tracked_set = set(tracked_raw)

    if "Cargo.lock" not in tracked_set:
        errors.append("[hygiene] Cargo.lock must remain tracked in git")

    for p in tracked_raw:
        if p in FORBIDDEN_TRACKED_EXACT or p.startswith(FORBIDDEN_TRACKED_PREFIXES):
            errors.append(f"[hygiene] local-only path must never be tracked in git: {p}")

    md_files = [
        p
        for p in tracked_raw
        if p.endswith(".md") and not (root / p).is_symlink() and (root / p).is_file()
    ]
    headings_cache: dict[Path, set[str]] = {}
    parsed_links: dict[str, list[str]] = {}

    for p in md_files:
        full = root / p
        anchors, links = extract_headings_and_links(full.read_text(encoding="utf-8"))
        headings_cache[full] = anchors
        parsed_links[p] = links

    for p, links in parsed_links.items():
        full = root / p
        for target in links:
            if not target or target.startswith(("http://", "https://", "mailto:")):
                continue
            if any(tok in target for tok in LOCAL_ONLY_LINK_TOKENS):
                errors.append(f"[docs] {p} contains local-only link target: {target}")
                continue
            path_part, _, frag = target.partition("#")
            if path_part == "":
                target_file = full
            else:
                target_file = (full.parent / path_part).resolve()
                try:
                    rel_target = target_file.relative_to(root.resolve()).as_posix()
                except ValueError:
                    errors.append(f"[docs] {p} link escapes repository root: {target}")
                    continue
                if rel_target in ("AGENTS.local.md", ".agents", "scripts", ".tars") or rel_target.startswith(
                    FORBIDDEN_TRACKED_PREFIXES
                ):
                    errors.append(f"[docs] {p} links to local-only path: {target}")
                    continue
                if not target_file.exists():
                    errors.append(f"[docs] {p} has broken local link: {target}")
                    continue
            if frag and target_file.is_file() and target_file.suffix == ".md":
                target_anchors = headings_cache.get(target_file)
                if target_anchors is None:
                    target_anchors, _ = extract_headings_and_links(
                        target_file.read_text(encoding="utf-8")
                    )
                    headings_cache[target_file] = target_anchors
                if frag not in target_anchors:
                    errors.append(
                        f"[docs] {p} has broken anchor #{frag} in {target_file.relative_to(root)}"
                    )

    return errors


def run_self_tests() -> list[str]:
    errors: list[str] = []

    mutual: Graph = {"alpha": {"beta"}, "beta": {"alpha"}}
    if find_mutual_pairs(mutual) != {("alpha", "beta")}:
        errors.append("[self-test] failed to detect synthetic mutual cycle")
    if tarjan_sccs(mutual) != [["alpha", "beta"]]:
        errors.append("[self-test] tarjan failed on synthetic mutual cycle")

    transitive: Graph = {"a": {"b"}, "b": {"c"}, "c": {"a"}}
    if find_mutual_pairs(transitive):
        errors.append("[self-test] unexpected mutual pair on 3-cycle")
    if tarjan_sccs(transitive) != [["a", "b", "c"]]:
        errors.append("[self-test] tarjan failed on 3-node transitive cycle")

    bad_tui: Graph = {"theme": {"app"}, "app": set()}
    tui_errs = validate_tui_layer_graph(bad_tui)
    if not any("L0 theme -> L2 app" in e for e in tui_errs):
        errors.append(f"[self-test] failed to reject upward TUI edge: {tui_errs}")

    anchors, links = extract_headings_and_links(
        "# Hello `world`!\n## Sub\n## Sub\n[ok](#sub-1)\n```sh\n[ignored](missing.md)\n```\n"
    )
    if "hello-world" not in anchors or "sub" not in anchors or "sub-1" not in anchors:
        errors.append(f"[self-test] heading slug mismatch: {anchors}")
    if links != ["#sub-1"]:
        errors.append(f"[self-test] fence/link extraction mismatch: {links}")

    return errors


def main(argv: list[str]) -> int:
    self_test = "--self-test" in argv
    unknown = [a for a in argv if a != "--self-test"]
    if unknown:
        print(f"Usage: {Path(__file__).name} [--self-test]", file=sys.stderr)
        return 2

    root = repo_root()
    members = load_workspace_members(root)
    errors: list[str] = []

    if self_test:
        errors.extend(run_self_tests())
    errors.extend(check_intra_crate_dags(root, members))
    errors.extend(check_tui_layers(root))
    errors.extend(check_ring_and_manifest_rules(root, members))
    errors.extend(check_source_layout(root, members, max_prod_lines=900))
    errors.extend(check_repo_and_doc_hygiene(root))

    if errors:
        print(f"check-workspace FAILED ({len(errors)} issue(s)):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    label = " (with --self-test)" if self_test else ""
    print(f"check-workspace OK: {len(members)} crates, TUI DAG, 5-ring boundaries, layout, and doc hygiene passed{label}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
