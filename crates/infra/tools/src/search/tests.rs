//! Tests for ripgrep argument assembly and JSON output capture.

use super::capture::{Capture, SearchLimit};
use super::*;

#[test]
fn arguments_keep_model_text_only_after_the_separator_and_in_globs() {
    let limits = WorkspaceToolLimits::default();
    let params = SearchParams {
        path: "src".into(),
        query: "--pre=/bin/sh -c evil".into(),
        max_matches: None,
        regex: None,
        ignore_case: None,
        glob: Some("*.rs".into()),
        context_lines: None,
        include_ignored: None,
    };
    let args = search_args(&params, "src", &limits);
    let rendered: Vec<String> = args
        .iter()
        .map(|argument| argument.to_str().unwrap().to_owned())
        .collect();
    assert_eq!(&rendered[..FIXED_ARGS.len()], FIXED_ARGS);
    let separator = rendered.iter().position(|arg| arg == "--").unwrap();
    assert_eq!(rendered[separator + 1], params.query);
    assert_eq!(rendered[separator + 2], "src");
    assert_eq!(
        rendered.iter().filter(|arg| arg.contains("--pre")).count(),
        1
    );
    assert_eq!(
        rendered
            .iter()
            .filter(|arg| arg.starts_with("--glob=*.rs"))
            .count(),
        1
    );
    assert_eq!(
        rendered
            .iter()
            .filter(|arg| arg.starts_with("--iglob=!"))
            .count(),
        VCS_EXCLUDES.len()
    );
    // Every VCS exclusion follows the model glob so the exclusion wins.
    let model_glob = rendered
        .iter()
        .position(|arg| arg == "--glob=*.rs")
        .unwrap();
    let first_exclusion = rendered
        .iter()
        .position(|arg| arg.starts_with("--iglob=!"))
        .unwrap();
    assert!(model_glob < first_exclusion);
}

#[test]
fn arguments_switch_literal_regex_case_context_and_ignored_switches() {
    let limits = WorkspaceToolLimits {
        max_search_depth: 6,
        max_file_scan_bytes: 4096,
        ..Default::default()
    };
    let params = SearchParams {
        path: ".".into(),
        query: "needle".into(),
        max_matches: None,
        regex: Some(true),
        ignore_case: Some(true),
        glob: Some("*.log".into()),
        context_lines: Some(3),
        include_ignored: Some(true),
    };
    let rendered: Vec<String> = search_args(&params, ".", &limits)
        .iter()
        .map(|argument| argument.to_str().unwrap().to_owned())
        .collect();
    assert!(!rendered.contains(&"--fixed-strings".to_owned()));
    assert!(rendered.contains(&"--ignore-case".to_owned()));
    assert!(rendered.contains(&"--context=3".to_owned()));
    assert!(rendered.contains(&"--no-ignore".to_owned()));
    assert!(rendered.contains(&"--max-depth=7".to_owned()));
    assert!(rendered.contains(&"--max-filesize=4096".to_owned()));
    assert!(rendered.contains(&"--regex-size-limit=1M".to_owned()));
    assert!(rendered.contains(&"--dfa-size-limit=1M".to_owned()));
    assert!(rendered.contains(&"--glob=*.log".to_owned()));

    let literal = SearchParams {
        regex: None,
        ignore_case: None,
        context_lines: Some(0),
        include_ignored: None,
        glob: None,
        ..params
    };
    let rendered: Vec<String> = search_args(&literal, ".", &limits)
        .iter()
        .map(|argument| argument.to_str().unwrap().to_owned())
        .collect();
    assert!(rendered.contains(&"--fixed-strings".to_owned()));
    assert!(rendered.contains(&"--case-sensitive".to_owned()));
    assert!(!rendered.iter().any(|arg| arg.starts_with("--context=")));
    assert!(!rendered.contains(&"--no-ignore".to_owned()));
}

#[test]
fn parser_keeps_matches_context_issues_and_summary_stats() {
    let limits = WorkspaceToolLimits::default();
    let mut capture = Capture::new(".".into(), 2, 200, &limits);
    let lines = [
        r#"{"type":"begin","data":{"path":{"text":"docs/a.txt"}}}"#,
        r#"{"type":"context","data":{"path":{"text":"docs/a.txt"},"lines":{"text":"before 1\n"},"line_number":1,"absolute_offset":0,"submatches":[]}}"#,
        r#"{"type":"context","data":{"path":{"text":"docs/a.txt"},"lines":{"text":"before 2\n"},"line_number":2,"absolute_offset":9,"submatches":[]}}"#,
        r#"{"type":"match","data":{"path":{"text":"docs/a.txt"},"lines":{"text":"a needle line\n"},"line_number":3,"absolute_offset":18,"submatches":[{"match":{"text":"needle"},"start":2,"end":8}]}}"#,
        r#"{"type":"context","data":{"path":{"text":"docs/a.txt"},"lines":{"text":"after 1\n"},"line_number":4,"absolute_offset":33,"submatches":[]}}"#,
        r#"{"type":"end","data":{"path":{"text":"docs/a.txt"},"binary_offset":null,"stats":{}}}"#,
        r#"{"data":{"elapsed_total":{"secs":0,"nanos":1,"human":"0s"},"stats":{"searches":1,"bytes_searched":42}},"type":"summary"}"#,
    ];
    for line in lines {
        assert!(capture.push(line).is_none());
    }
    let (output, stats, complete, issues) = capture.finish();
    assert!(complete);
    assert_eq!(issues, 0);
    assert_eq!(output["matches"][0]["path"], "docs/a.txt");
    assert_eq!(output["matches"][0]["line"], 3);
    assert_eq!(output["matches"][0]["text"], "a needle line");
    assert_eq!(output["matches"][0]["snippet_truncated"], false);
    assert_eq!(output["matches"][0]["before"][0]["text"], "before 1");
    assert_eq!(output["matches"][0]["before"][1]["line"], 2);
    assert_eq!(output["matches"][0]["after"][0]["text"], "after 1");
    assert_eq!(output["scanned_files"], Value::Null);
    assert_eq!(output["limit_reason"], Value::Null);
    let stats = stats.expect("summary stats");
    assert_eq!(stats.files, 1);
    assert_eq!(stats.bytes, 42);
}

#[test]
fn parser_attaches_after_context_under_a_dot_root() {
    // rg prefixes every path with `./` when the search root is `.`.
    let limits = WorkspaceToolLimits::default();
    let mut capture = Capture::new(".".into(), 1, 200, &limits);
    let lines = [
        r#"{"type":"begin","data":{"path":{"text":"./a.txt"}}}"#,
        r#"{"type":"context","data":{"path":{"text":"./a.txt"},"lines":{"text":"before\n"},"line_number":1,"absolute_offset":0,"submatches":[]}}"#,
        r#"{"type":"match","data":{"path":{"text":"./a.txt"},"lines":{"text":"needle\n"},"line_number":2,"absolute_offset":7,"submatches":[{"match":{"text":"needle"},"start":0,"end":6}]}}"#,
        r#"{"type":"context","data":{"path":{"text":"./a.txt"},"lines":{"text":"after\n"},"line_number":3,"absolute_offset":14,"submatches":[]}}"#,
        r#"{"type":"end","data":{"path":{"text":"./a.txt"},"binary_offset":null,"stats":{}}}"#,
    ];
    for line in lines {
        assert!(capture.push(line).is_none());
    }
    let (output, _, _, _) = capture.finish();
    assert_eq!(output["matches"][0]["path"], "a.txt");
    assert_eq!(output["matches"][0]["before"][0]["text"], "before");
    assert_eq!(output["matches"][0]["after"][0]["text"], "after");
    assert_eq!(output["matches"][0]["after"][0]["line"], 3);
}

#[test]
fn a_dash_leading_path_is_not_read_as_standard_input() {
    let limits = WorkspaceToolLimits::default();
    let params = SearchParams {
        path: "-".into(),
        query: "needle".into(),
        max_matches: None,
        regex: None,
        ignore_case: None,
        glob: None,
        context_lines: None,
        include_ignored: None,
    };
    for (path, expected) in [("-", "./-"), ("-dir/file", "./-dir/file"), ("src", "src")] {
        let args = search_args(&params, path, &limits);
        assert_eq!(args.last().unwrap().to_str().unwrap(), expected);
    }
}

#[test]
fn the_exclusion_globs_cover_every_refused_metadata_directory() {
    let expected: Vec<String> = Workspace::VCS_METADATA
        .iter()
        .map(|name| format!("!{name}"))
        .collect();
    assert_eq!(VCS_EXCLUDES, expected.as_slice());
}

#[test]
fn parser_marks_stderr_lines_as_incomplete_issues() {
    let limits = WorkspaceToolLimits::default();
    let mut capture = Capture::new(".".into(), 0, 200, &limits);
    capture.push_stderr("rg: denied/private: Permission denied (os error 13)");
    capture.push_stderr("rg: another: I/O error");
    let (output, _stats, complete, issues) = capture.finish();
    assert!(!complete);
    assert_eq!(issues, 2);
    assert_eq!(output["complete"], false);
    assert_eq!(output["truncated"], false);
    assert_eq!(output["issues"][0]["path"], "denied/private");
    assert_eq!(
        output["issues"][0]["reason"],
        "Permission denied (os error 13)"
    );
}

#[test]
fn parser_stops_at_the_match_limit_and_drops_the_extra_match() {
    let limits = WorkspaceToolLimits {
        max_search_matches: 1,
        ..Default::default()
    };
    let mut capture = Capture::new(".".into(), 0, 1, &limits);
    let first = r#"{"type":"match","data":{"path":{"text":"a"},"lines":{"text":"needle\n"},"line_number":1,"submatches":[{"start":0,"end":6}]}}"#;
    let second = r#"{"type":"match","data":{"path":{"text":"a"},"lines":{"text":"needle\n"},"line_number":2,"submatches":[{"start":0,"end":6}]}}"#;
    assert!(capture.push(first).is_none());
    assert_eq!(capture.push(second), Some(SearchLimit::MaxMatches));
    let (output, _stats, complete, _issues) = capture.finish();
    assert!(!complete);
    assert_eq!(output["limit_reason"], "max_matches");
    assert_eq!(output["truncated"], true);
    assert_eq!(output["matches"].as_array().unwrap().len(), 1);
}

#[test]
fn parser_drops_matches_that_do_not_fit_the_result_budget() {
    let limits = WorkspaceToolLimits {
        max_output_bytes: 1024,
        ..Default::default()
    };
    let mut capture = Capture::new(".".into(), 0, 200, &limits);
    let limits_match = r#"{"type":"match","data":{"path":{"text":"a"},"lines":{"text":"needle\n"},"line_number":1,"submatches":[{"start":0,"end":6}]}}"#;
    let mut stopped = None;
    for _ in 0..64 {
        if let Some(limit) = capture.push(limits_match) {
            stopped = Some(limit);
            break;
        }
    }
    assert_eq!(stopped, Some(SearchLimit::OutputBytes));
    let (output, _stats, complete, _issues) = capture.finish();
    assert!(!complete);
    assert_eq!(output["limit_reason"], "output_bytes");
    assert!(serde_json::to_vec(&output).unwrap().len() <= 1024);
}
