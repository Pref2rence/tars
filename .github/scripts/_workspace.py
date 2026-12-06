from __future__ import annotations

import glob
import os
import re
from pathlib import Path
from typing import Any


def repo_root() -> Path:
    return Path(__file__).resolve().parents[2]


def load_toml(path: Path) -> dict[str, Any]:
    raw = path.read_text(encoding="utf-8")
    try:
        import tomllib  # type: ignore[import-not-found]

        return tomllib.loads(raw)
    except ModuleNotFoundError:
        return _parse_toml_fallback(raw)


def _strip_toml_comment(line: str) -> str:
    in_dq = False
    in_sq = False
    escaped = False
    for idx, ch in enumerate(line):
        if escaped:
            escaped = False
            continue
        if in_dq:
            if ch == "\\":
                escaped = True
            elif ch == '"':
                in_dq = False
        elif in_sq:
            if ch == "'":
                in_sq = False
        else:
            if ch == '"':
                in_dq = True
            elif ch == "'":
                in_sq = True
            elif ch == "#":
                return line[:idx]
    return line


def _split_top_level(text: str, sep: str = ",") -> list[str]:
    parts: list[str] = []
    cur: list[str] = []
    depth_br = 0
    depth_brace = 0
    in_dq = False
    in_sq = False
    escaped = False
    for ch in text:
        if escaped:
            cur.append(ch)
            escaped = False
            continue
        if in_dq:
            cur.append(ch)
            if ch == "\\":
                escaped = True
            elif ch == '"':
                in_dq = False
            continue
        if in_sq:
            cur.append(ch)
            if ch == "'":
                in_sq = False
            continue
        if ch == '"':
            in_dq = True
            cur.append(ch)
        elif ch == "'":
            in_sq = True
            cur.append(ch)
        elif ch == "[":
            depth_br += 1
            cur.append(ch)
        elif ch == "]":
            depth_br -= 1
            cur.append(ch)
        elif ch == "{":
            depth_brace += 1
            cur.append(ch)
        elif ch == "}":
            depth_brace -= 1
            cur.append(ch)
        elif ch == sep and depth_br == 0 and depth_brace == 0:
            part = "".join(cur).strip()
            if part:
                parts.append(part)
            cur = []
        else:
            cur.append(ch)
    tail = "".join(cur).strip()
    if tail:
        parts.append(tail)
    return parts


def _parse_dotted_key(raw_key: str) -> list[str]:
    keys: list[str] = []
    cur: list[str] = []
    in_dq = False
    in_sq = False
    escaped = False
    for ch in raw_key.strip():
        if escaped:
            cur.append(ch)
            escaped = False
            continue
        if in_dq:
            if ch == "\\":
                escaped = True
            elif ch == '"':
                in_dq = False
                keys.append("".join(cur))
                cur = []
            else:
                cur.append(ch)
        elif in_sq:
            if ch == "'":
                in_sq = False
                keys.append("".join(cur))
                cur = []
            else:
                cur.append(ch)
        elif ch == '"':
            in_dq = True
        elif ch == "'":
            in_sq = True
        elif ch == ".":
            tok = "".join(cur).strip()
            if tok:
                keys.append(tok)
            cur = []
        else:
            cur.append(ch)
    tok = "".join(cur).strip()
    if tok:
        keys.append(tok)
    return keys


def _parse_value(val: str) -> Any:
    val = val.strip()
    if val == "true":
        return True
    if val == "false":
        return False
    if (val.startswith('"') and val.endswith('"')) or (
        val.startswith("'") and val.endswith("'")
    ):
        inner = val[1:-1]
        if val.startswith('"'):
            inner = inner.replace('\\"', '"').replace("\\\\", "\\")
        return inner
    if val.startswith("[") and val.endswith("]"):
        inner = val[1:-1].strip()
        if not inner:
            return []
        return [_parse_value(item) for item in _split_top_level(inner)]
    if val.startswith("{") and val.endswith("}"):
        inner = val[1:-1].strip()
        out: dict[str, Any] = {}
        if not inner:
            return out
        for pair in _split_top_level(inner):
            k_raw, v_raw = _split_key_val(pair)
            _set_nested(out, _parse_dotted_key(k_raw), _parse_value(v_raw))
        return out
    if re.fullmatch(r"[+-]?\d+", val):
        return int(val)
    return val


def _split_key_val(stmt: str) -> tuple[str, str]:
    in_dq = False
    in_sq = False
    escaped = False
    for idx, ch in enumerate(stmt):
        if escaped:
            escaped = False
            continue
        if in_dq:
            if ch == "\\":
                escaped = True
            elif ch == '"':
                in_dq = False
        elif in_sq:
            if ch == "'":
                in_sq = False
        else:
            if ch == '"':
                in_dq = True
            elif ch == "'":
                in_sq = True
            elif ch == "=":
                return stmt[:idx].strip(), stmt[idx + 1 :].strip()
    raise ValueError(f"invalid TOML key-value statement: {stmt!r}")


def _set_nested(target: dict[str, Any], path: list[str], value: Any) -> None:
    cur: Any = target
    for part in path[:-1]:
        if part not in cur or not isinstance(cur[part], dict):
            cur[part] = {}
        cur = cur[part]
    cur[path[-1]] = value


def _ensure_table(root: dict[str, Any], path: list[str], is_array: bool) -> dict[str, Any]:
    cur: Any = root
    for idx, part in enumerate(path):
        is_last = idx == len(path) - 1
        if is_last and is_array:
            arr = cur.setdefault(part, [])
            if not isinstance(arr, list):
                raise ValueError(f"expected array table for {path}")
            entry: dict[str, Any] = {}
            arr.append(entry)
            return entry
        nxt = cur.get(part)
        if isinstance(nxt, list):
            cur = nxt[-1]
        elif isinstance(nxt, dict):
            cur = nxt
        else:
            cur[part] = {}
            cur = cur[part]
    return cur


def _balanced_delimiters(text: str) -> bool:
    depth_br = 0
    depth_brace = 0
    in_dq = False
    in_sq = False
    escaped = False
    for ch in text:
        if escaped:
            escaped = False
            continue
        if in_dq:
            if ch == "\\":
                escaped = True
            elif ch == '"':
                in_dq = False
        elif in_sq:
            if ch == "'":
                in_sq = False
        else:
            if ch == '"':
                in_dq = True
            elif ch == "'":
                in_sq = True
            elif ch == "[":
                depth_br += 1
            elif ch == "]":
                depth_br -= 1
            elif ch == "{":
                depth_brace += 1
            elif ch == "}":
                depth_brace -= 1
    return not in_dq and not in_sq and depth_br <= 0 and depth_brace <= 0


def _parse_toml_fallback(raw: str) -> dict[str, Any]:
    """Minimal stdlib-only TOML subset parser for Cargo.toml on Python 3.9/3.10."""
    root: dict[str, Any] = {}
    current_table = root
    pending = ""
    for raw_line in raw.splitlines():
        cleaned = _strip_toml_comment(raw_line).strip()
        if not cleaned and not pending:
            continue
        if pending:
            pending = pending + " " + cleaned
            if not _balanced_delimiters(pending):
                continue
            stmt = pending
            pending = ""
            k_raw, v_raw = _split_key_val(stmt)
            _set_nested(current_table, _parse_dotted_key(k_raw), _parse_value(v_raw))
            continue
        if cleaned.startswith("[[") and cleaned.endswith("]]"):
            header = _parse_dotted_key(cleaned[2:-2])
            current_table = _ensure_table(root, header, is_array=True)
            continue
        if cleaned.startswith("[") and cleaned.endswith("]"):
            header = _parse_dotted_key(cleaned[1:-1])
            current_table = _ensure_table(root, header, is_array=False)
            continue
        if not _balanced_delimiters(cleaned):
            pending = cleaned
            continue
        k_raw, v_raw = _split_key_val(cleaned)
        _set_nested(current_table, _parse_dotted_key(k_raw), _parse_value(v_raw))
    if pending:
        k_raw, v_raw = _split_key_val(pending)
        _set_nested(current_table, _parse_dotted_key(k_raw), _parse_value(v_raw))
    return root


def load_workspace_members(root: Path) -> list[dict[str, Any]]:
    root_manifest = load_toml(root / "Cargo.toml")
    members = root_manifest.get("workspace", {}).get("members", [])
    out: list[dict[str, Any]] = []
    for rel in members:
        manifest_path = root / rel / "Cargo.toml"
        data = load_toml(manifest_path)
        pkg = data.get("package", {})
        name = pkg.get("name", "")
        out.append(
            {
                "name": name,
                "rel_dir": rel.replace(os.sep, "/"),
                "dir": root / rel,
                "manifest_path": manifest_path,
                "manifest": data,
            }
        )
    return out


def collect_crate_deps(manifest: dict[str, Any], include_dev: bool = False) -> set[str]:
    deps = set(manifest.get("dependencies", {}).keys())
    if include_dev:
        deps.update(manifest.get("dev-dependencies", {}).keys())
    for target_cfg in manifest.get("target", {}).values():
        if isinstance(target_cfg, dict):
            deps.update(target_cfg.get("dependencies", {}).keys())
            if include_dev:
                deps.update(target_cfg.get("dev-dependencies", {}).keys())
    return deps
