//! Intra-crate module DAG guard ensuring newly extracted crates stay cycle-free
//! and legacy cycle allowlists strictly shrink across migration phases.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

type Graph = BTreeMap<String, BTreeSet<String>>;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/kernel lives two levels below workspace root")
        .to_path_buf()
}

fn is_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn strip_inline_comment(line: &str) -> &str {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") {
        return "";
    }
    if let Some(pos) = line.find("//") {
        let prefix = &line[..pos];
        if !prefix.contains('"') {
            return prefix;
        }
    }
    line
}

fn extract_targets(line: &str, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(idx) = rest.find(prefix) {
        if idx > 0 && is_ident_char(rest.as_bytes()[idx - 1]) {
            rest = &rest[idx + prefix.len()..];
            continue;
        }
        let after = &rest[idx + prefix.len()..];
        let ident_len = after.bytes().take_while(|&b| is_ident_char(b)).count();
        if ident_len > 0 {
            out.push(after[..ident_len].to_owned());
            rest = &after[ident_len..];
        } else {
            rest = after;
        }
    }
    out
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()))
        .map(|res| res.expect("read_dir entry"))
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn build_module_graph(base_dir: &Path, prefixes: &[&str]) -> Graph {
    let mut files = Vec::new();
    collect_rs_files(base_dir, &mut files);

    let mut graph: Graph = BTreeMap::new();
    for path in files {
        let rel = path.strip_prefix(base_dir).expect("relative path");
        let rel_str = rel.to_string_lossy();
        let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if rel_str == "lib.rs"
            || rel_str == "main.rs"
            || rel_str.contains("/tests/")
            || rel_str.starts_with("tests/")
            || file_name == "tests.rs"
            || file_name.ends_with("_tests.rs")
        {
            continue;
        }

        let top_module = rel
            .components()
            .next()
            .expect("non-empty relative path")
            .as_os_str()
            .to_string_lossy()
            .trim_end_matches(".rs")
            .to_owned();

        let content = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        let lines: Vec<&str> = content.lines().collect();

        let mut prod_end = lines.len();
        for idx in 0..lines.len().saturating_sub(1) {
            if lines[idx].trim() == "#[cfg(test)]"
                && lines[idx + 1].trim_start().starts_with("mod tests {")
            {
                prod_end = idx;
                break;
            }
        }

        let edges = graph.entry(top_module.clone()).or_default();
        for line in &lines[..prod_end] {
            let code = strip_inline_comment(line);
            for prefix in prefixes {
                for target in extract_targets(code, prefix) {
                    if target != top_module {
                        edges.insert(target);
                    }
                }
            }
        }
    }
    graph
}

fn find_mutual_pairs(graph: &Graph) -> BTreeSet<(String, String)> {
    let mut pairs = BTreeSet::new();
    for (src, targets) in graph {
        for dst in targets {
            if src < dst && graph.get(dst).is_some_and(|back| back.contains(src)) {
                pairs.insert((src.clone(), dst.clone()));
            }
        }
    }
    pairs
}

fn tarjan_sccs(graph: &Graph) -> Vec<Vec<String>> {
    struct State<'a> {
        graph: &'a Graph,
        index: usize,
        indices: BTreeMap<String, usize>,
        lowlink: BTreeMap<String, usize>,
        stack: Vec<String>,
        on_stack: BTreeSet<String>,
        sccs: Vec<Vec<String>>,
    }

    fn strongconnect(v: &str, state: &mut State<'_>) {
        let v_idx = state.index;
        state.indices.insert(v.to_owned(), v_idx);
        state.lowlink.insert(v.to_owned(), v_idx);
        state.index += 1;
        state.stack.push(v.to_owned());
        state.on_stack.insert(v.to_owned());

        if let Some(neighbors) = state.graph.get(v) {
            for w in neighbors {
                if !state.indices.contains_key(w) {
                    strongconnect(w, state);
                    let w_low = state.lowlink[w];
                    let v_low = state.lowlink[v];
                    if w_low < v_low {
                        state.lowlink.insert(v.to_owned(), w_low);
                    }
                } else if state.on_stack.contains(w) {
                    let w_idx = state.indices[w];
                    let v_low = state.lowlink[v];
                    if w_idx < v_low {
                        state.lowlink.insert(v.to_owned(), w_idx);
                    }
                }
            }
        }

        if state.lowlink[v] == state.indices[v] {
            let mut scc = Vec::new();
            while let Some(w) = state.stack.pop() {
                state.on_stack.remove(&w);
                let done = w == v;
                scc.push(w);
                if done {
                    break;
                }
            }
            if scc.len() > 1 {
                scc.sort();
                state.sccs.push(scc);
            }
        }
    }

    let mut nodes: BTreeSet<String> = graph.keys().cloned().collect();
    for targets in graph.values() {
        nodes.extend(targets.iter().cloned());
    }

    let mut state = State {
        graph,
        index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        sccs: Vec::new(),
    };
    for node in nodes {
        if !state.indices.contains_key(&node) {
            strongconnect(&node, &mut state);
        }
    }
    state.sccs.sort();
    state.sccs
}

fn assert_zero_cycles(label: &str, base_dir: &Path, prefixes: &[&str]) {
    let graph = build_module_graph(base_dir, prefixes);
    let pairs = find_mutual_pairs(&graph);
    let sccs = tarjan_sccs(&graph);
    assert!(
        pairs.is_empty() && sccs.is_empty(),
        "{label} must have 0 intra-crate module cycles; found pairs={pairs:?}, sccs={sccs:?}"
    );
}

fn assert_matches_shrinking_allowlist(
    label: &str,
    base_dir: &Path,
    prefixes: &[&str],
    allowlist: &[(&str, &str)],
) {
    let graph = build_module_graph(base_dir, prefixes);
    let observed = find_mutual_pairs(&graph);
    let expected: BTreeSet<(String, String)> = allowlist
        .iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect();

    let unexpected: Vec<_> = observed.difference(&expected).collect();
    let stale: Vec<_> = expected.difference(&observed).collect();
    assert!(
        unexpected.is_empty() && stale.is_empty(),
        "{label} mutual-pair allowlist drift: unexpected={unexpected:?}, stale={stale:?}"
    );
}

#[test]
fn ring_zero_crates_have_zero_intra_crate_cycles() {
    let root = workspace_root();
    assert_zero_cycles("tars-kernel", &root.join("crates/kernel/src"), &["crate::"]);
    assert_zero_cycles(
        "tars-sandbox",
        &root.join("crates/infra/sandbox/src"),
        &["crate::"],
    );
}

#[test]
fn ring_one_domain_crates_have_zero_intra_crate_cycles() {
    let root = workspace_root();
    assert_zero_cycles(
        "tars-catalog",
        &root.join("crates/domain/catalog/src"),
        &["crate::"],
    );
    assert_zero_cycles(
        "tars-governance",
        &root.join("crates/domain/governance/src"),
        &["crate::"],
    );
    assert_zero_cycles(
        "tars-execution",
        &root.join("crates/domain/execution/src"),
        &["crate::"],
    );
    assert_zero_cycles(
        "tars-context",
        &root.join("crates/domain/context/src"),
        &["crate::"],
    );
}

#[test]
fn ring_two_infra_crates_have_zero_intra_crate_cycles() {
    let root = workspace_root();
    assert_zero_cycles(
        "tars-config",
        &root.join("crates/infra/config/src"),
        &["crate::"],
    );
    assert_zero_cycles(
        "tars-tools",
        &root.join("crates/infra/tools/src"),
        &["crate::"],
    );
    assert_zero_cycles(
        "tars-store-sqlite",
        &root.join("crates/infra/store-sqlite/src"),
        &["crate::"],
    );
    assert_zero_cycles(
        "tars-extensions",
        &root.join("crates/infra/extensions/src"),
        &["crate::"],
    );
}

#[test]
fn legacy_crates_strictly_match_shrinking_allowlist() {
    let root = workspace_root();

    // Reduced from 20 -> 11 (Phase 1) -> 9 (Phase 2A) -> 7 (Phase 2B: tars-execution)
    // -> 6 (Phase 2C-1: tars-context) -> 3 (Phase 2C-2: compact/export) -> 2 (Phase 3B-1: tars-tools)
    // -> 1 (Phase 4A: assembly/session).
    // Subsequent phases must only remove pairs from this list.
    assert_matches_shrinking_allowlist(
        "tars-core",
        &root.join("crates/core/src"),
        &["crate::"],
        &[("agent", "application")],
    );

    assert_matches_shrinking_allowlist(
        "tars-tui",
        &root.join("crates/tui/src"),
        &["crate::"],
        &[
            ("app", "input"),
            ("app", "render"),
            ("app", "transcript"),
            ("render", "transcript"),
        ],
    );

    assert_matches_shrinking_allowlist(
        "tars-cli",
        &root.join("crates/cli/src/cli"),
        &["crate::cli::", "super::"],
        &[
            ("auth", "command"),
            ("command", "completions"),
            ("command", "doctor"),
            ("command", "execute"),
            ("command", "mcp"),
            ("command", "print"),
            ("command", "session"),
            ("command", "tools"),
            ("command", "trust"),
        ],
    );
}

#[test]
fn cycle_detector_catches_synthetic_mutual_and_transitive_cycles() {
    let mut mutual = Graph::new();
    mutual.insert("alpha".into(), BTreeSet::from(["beta".into()]));
    mutual.insert("beta".into(), BTreeSet::from(["alpha".into()]));
    assert_eq!(
        find_mutual_pairs(&mutual),
        BTreeSet::from([("alpha".into(), "beta".into())])
    );
    assert_eq!(
        tarjan_sccs(&mutual),
        vec![vec!["alpha".to_owned(), "beta".to_owned()]]
    );

    let mut transitive = Graph::new();
    transitive.insert("a".into(), BTreeSet::from(["b".into()]));
    transitive.insert("b".into(), BTreeSet::from(["c".into()]));
    transitive.insert("c".into(), BTreeSet::from(["a".into()]));
    assert!(find_mutual_pairs(&transitive).is_empty());
    assert_eq!(
        tarjan_sccs(&transitive),
        vec![vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]]
    );
}
