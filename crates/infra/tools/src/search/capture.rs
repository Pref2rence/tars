//! Bounded accumulation and JSON formatting for `rg --json` search output.

use serde_json::{Value, json};
use std::collections::VecDeque;
use tars_kernel::definition::WorkspaceToolLimits;

/// Result bytes reserved for the tool envelope around a search result.
const RESULT_RESERVE: usize = 1024;
/// At most this many `rg` stderr observations become issues.
const MAX_ISSUES: usize = 32;
/// Longest stderr line kept as an issue reason.
const MAX_ISSUE_BYTES: usize = 512;
/// Longest context line kept in a result.
const MAX_CONTEXT_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchLimit {
    MaxMatches,
    OutputBytes,
}

#[derive(Clone, Copy)]
pub(crate) struct Stats {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

struct LastMatch {
    index: usize,
    path: String,
    after: usize,
}

/// Bounded accumulation of one `rg --json` run.
pub(crate) struct Capture {
    output: Value,
    context_lines: usize,
    pending: VecDeque<(u64, String)>,
    last_match: Option<LastMatch>,
    match_count: usize,
    issue_count: usize,
    complete: bool,
    limit_reason: Option<&'static str>,
    stats: Option<Stats>,
    match_limit: usize,
    max_output_bytes: usize,
}

impl Capture {
    pub(crate) fn new(
        path: String,
        context_lines: usize,
        match_limit: usize,
        limits: &WorkspaceToolLimits,
    ) -> Self {
        Self {
            output: json!({
                "path": path,
                "matches": [],
                "issues": [],
                "complete": true,
                "truncated": false,
                "limit_reason": null,
            }),
            context_lines,
            pending: VecDeque::new(),
            last_match: None,
            match_count: 0,
            issue_count: 0,
            complete: true,
            limit_reason: None,
            stats: None,
            match_limit,
            max_output_bytes: limits.max_output_bytes,
        }
    }

    /// Add one `rg --json` line. Returns a limit when reading must stop.
    pub(crate) fn push(&mut self, line: &str) -> Option<SearchLimit> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return None;
        };
        let kind = message.get("type").and_then(Value::as_str);
        let limit = match kind {
            Some("begin") => {
                self.begin();
                None
            }
            Some("match") => self.matches(&message),
            Some("context") => self.context(&message),
            Some("end") => {
                self.pending.clear();
                self.last_match = None;
                None
            }
            Some("summary") => {
                self.summary(&message);
                None
            }
            _ => None,
        };
        limit.or_else(|| self.overflow())
    }

    fn begin(&mut self) {
        self.pending.clear();
        self.last_match = None;
    }

    fn matches(&mut self, message: &Value) -> Option<SearchLimit> {
        if self.match_count >= self.match_limit {
            self.complete = false;
            self.limit_reason = Some("max_matches");
            return Some(SearchLimit::MaxMatches);
        }
        let data = message.get("data")?;
        let Some(path) = data.pointer("/path/text").and_then(Value::as_str) else {
            self.issue("", "unreadable match path");
            return None;
        };
        let path = normalize_path(path);
        let Some(raw_line) = data.pointer("/lines/text").and_then(Value::as_str) else {
            self.issue(&path, "binary_match");
            return None;
        };
        let line_number = data.get("line_number").and_then(Value::as_u64).unwrap_or(0);
        let text = line_text(raw_line);
        let (start, end) = first_submatch(data).unwrap_or((0, 0));
        let (snippet, snippet_truncated) = snippet(&text, start, end);
        let mut object = json!({
            "path": path,
            "line": line_number,
            "text": snippet,
            "snippet_truncated": snippet_truncated,
        });
        if self.context_lines > 0 {
            let before = self
                .pending
                .drain(..)
                .map(|(line, text)| json!({"line": line, "text": text}))
                .collect::<Vec<_>>();
            self.pending.clear();
            object["before"] = json!(before);
            object["after"] = json!([]);
        }
        self.output["matches"]
            .as_array_mut()
            .expect("matches array")
            .push(object);
        let index = self.output["matches"]
            .as_array()
            .expect("matches array")
            .len()
            - 1;
        self.match_count += 1;
        self.last_match = Some(LastMatch {
            index,
            path,
            after: 0,
        });
        None
    }

    fn context(&mut self, message: &Value) -> Option<SearchLimit> {
        if self.context_lines == 0 {
            return None;
        }
        let data = message.get("data")?;
        // Same normalization as matches: rg reports `./file` under a `.` root.
        let path = normalize_path(data.pointer("/path/text").and_then(Value::as_str)?);
        let raw_line = data.pointer("/lines/text").and_then(Value::as_str)?;
        let line_number = data.get("line_number").and_then(Value::as_u64).unwrap_or(0);
        let text = bounded_context(line_text(raw_line));
        if let Some(last) = &mut self.last_match
            && last.path == path
            && last.after < self.context_lines
        {
            let index = last.index;
            last.after += 1;
            self.output["matches"][index]["after"]
                .as_array_mut()
                .expect("after array")
                .push(json!({"line": line_number, "text": text.clone()}));
        }
        self.pending.push_back((line_number, text));
        while self.pending.len() > self.context_lines {
            self.pending.pop_front();
        }
        None
    }

    fn summary(&mut self, message: &Value) {
        let Some(stats) = message.pointer("/data/stats") else {
            return;
        };
        self.stats = Some(Stats {
            files: stats.get("searches").and_then(Value::as_u64).unwrap_or(0),
            bytes: stats
                .get("bytes_searched")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        });
    }

    pub(crate) fn push_stderr(&mut self, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return;
        }
        let body = line.strip_prefix("rg: ").unwrap_or(line);
        if let Some((path, reason)) = body.split_once(": ") {
            let path = normalize_path(path);
            self.issue(&path, reason);
        } else {
            self.issue("", body);
        }
    }

    fn issue(&mut self, path: &str, reason: &str) {
        self.complete = false;
        if self.issue_count >= MAX_ISSUES {
            return;
        }
        self.issue_count += 1;
        let reason = bounded_reason(reason);
        self.output["issues"]
            .as_array_mut()
            .expect("issues array")
            .push(json!({"path": path, "reason": reason}));
    }

    /// Stop when the bounded result no longer fits; the last matches are
    /// dropped so earlier matches stay readable.
    fn overflow(&mut self) -> Option<SearchLimit> {
        let budget = self.max_output_bytes.saturating_sub(RESULT_RESERVE);
        let over =
            |value: &Value| serde_json::to_vec(value).map_or(true, |bytes| bytes.len() > budget);
        if !over(&self.output) {
            return None;
        }
        while self.output["matches"]
            .as_array()
            .is_some_and(|matches| !matches.is_empty())
            && over(&self.output)
        {
            self.output["matches"]
                .as_array_mut()
                .expect("matches array")
                .pop();
            self.match_count = self.match_count.saturating_sub(1);
            self.last_match = None;
        }
        self.complete = false;
        self.limit_reason = Some("output_bytes");
        Some(SearchLimit::OutputBytes)
    }

    pub(crate) fn finish(mut self) -> (Value, Option<Stats>, bool, usize) {
        let complete = self.complete && self.limit_reason.is_none();
        self.output["complete"] = json!(complete);
        self.output["truncated"] = json!(self.limit_reason.is_some());
        self.output["limit_reason"] = json!(self.limit_reason);
        (self.output, self.stats, complete, self.issue_count)
    }
}

pub(crate) fn matches_empty(content: &Value) -> bool {
    content["matches"]
        .as_array()
        .is_none_or(|matches| matches.is_empty())
}

pub(crate) fn stderr_message(content: &Value) -> String {
    let mut lines: Vec<String> = content["issues"]
        .as_array()
        .map(|issues| {
            issues
                .iter()
                .filter_map(|issue| {
                    let path = issue["path"].as_str().unwrap_or_default();
                    let reason = issue["reason"].as_str().unwrap_or_default();
                    if path.is_empty() {
                        (!reason.is_empty()).then(|| reason.to_owned())
                    } else {
                        Some(format!("{path}: {reason}"))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if lines.is_empty() {
        return "ripgrep exited with status 2".into();
    }
    let mut message = String::new();
    for line in lines.drain(..).take(8) {
        if !message.is_empty() {
            message.push_str("; ");
        }
        message.push_str(&line);
    }
    if message.len() > 2048 {
        let mut end = 2048;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    message
}

fn normalize_path(path: &str) -> String {
    let path = path.strip_prefix("./").unwrap_or(path);
    if path.is_empty() {
        ".".into()
    } else {
        path.to_owned()
    }
}

fn line_text(raw: &str) -> String {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    let line = line.strip_suffix('\r').unwrap_or(line);
    line.to_owned()
}

fn bounded_context(text: String) -> String {
    if text.len() <= MAX_CONTEXT_BYTES {
        return text;
    }
    let mut end = MAX_CONTEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn bounded_reason(text: &str) -> String {
    if text.len() <= MAX_ISSUE_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_ISSUE_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn first_submatch(data: &Value) -> Option<(usize, usize)> {
    let submatch = data.get("submatches")?.as_array()?.first()?;
    Some((
        submatch.get("start")?.as_u64()? as usize,
        submatch.get("end")?.as_u64()? as usize,
    ))
}

/// Take at most 128 bytes around the match, never splitting a scalar.
fn snippet(line: &str, start: usize, end: usize) -> (String, bool) {
    let line_len = line.len();
    let start = start.min(line_len);
    let end = end.clamp(start, line_len);
    let mut snippet_start = start.saturating_sub(128);
    while !line.is_char_boundary(snippet_start) {
        snippet_start += 1;
    }
    let mut snippet_end = end.saturating_add(128).min(line_len);
    while !line.is_char_boundary(snippet_end) {
        snippet_end -= 1;
    }
    let snippet = &line[snippet_start..snippet_end];
    (snippet.to_owned(), snippet.len() < line_len)
}
