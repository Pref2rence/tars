//! Strict schema validation and normalization for built-in workspace tool arguments.
// Workspace tools run only on Unix; elsewhere this code is compiled but unused.
#![cfg_attr(not(unix), allow(dead_code, unused_imports, unused_variables))]

use crate::workspace::Workspace;
use globset::{GlobBuilder, GlobMatcher};
use serde::Deserialize;
use std::borrow::Cow;
use std::path::Path;
use tars_kernel::definition::{
    CommandSettings, WorkspaceTool, WorkspaceToolLimits, WriteToolLimits,
};

/// Parameters for `list_directory`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    /// Workspace directory path.
    pub path: String,
    /// Maximum entries returned.
    pub limit: Option<usize>,
}

/// Parameters for `read_file`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    /// Workspace file path.
    pub path: String,
    /// One-based starting line number.
    pub start_line: Option<usize>,
    /// Maximum lines to return.
    pub max_lines: Option<usize>,
}

/// Parameters for `search_text`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchParams {
    /// Workspace directory or regular file path.
    pub path: String,
    /// Literal or regex query text.
    pub query: String,
    /// Maximum matches returned.
    pub max_matches: Option<usize>,
    /// Interpret the query as a regular expression instead of a literal.
    pub regex: Option<bool>,
    /// Match case-insensitively; the default is case-sensitive.
    pub ignore_case: Option<bool>,
    /// One inclusive glob filter, passed to `rg` as `--glob=<value>`.
    pub glob: Option<String>,
    /// Context lines around each match, at most three.
    pub context_lines: Option<u8>,
    /// Also search files excluded by ignore rules; version-control
    /// directories stay excluded.
    pub include_ignored: Option<bool>,
}

/// Parameters for `find_files`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindFilesParams {
    /// Optional workspace root directory (defaults to `"."`).
    pub path: Option<String>,
    /// Optional glob filter pattern.
    pub pattern: Option<String>,
    /// Maximum matched files returned.
    pub max_results: Option<usize>,
    /// Maximum directory traversal depth.
    pub max_depth: Option<usize>,
    /// Match pattern case-insensitively.
    pub ignore_case: Option<bool>,
    /// Include files excluded by `.gitignore`/`.ignore`.
    pub include_ignored: Option<bool>,
}

/// Parameters for `write_file`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteParams {
    /// Workspace target file path.
    pub path: String,
    /// Full replacement UTF-8 text.
    pub content: String,
}

/// One exact text replacement inside [`EditParams`].
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditSegment {
    /// Exact text to locate and replace.
    pub old_text: String,
    /// Replacement text.
    pub new_text: String,
}

/// Parameters for `edit_file`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditParams {
    /// Workspace target file path.
    pub path: String,
    /// Simultaneous exact text replacement segments.
    pub edits: Vec<EditSegment>,
}

/// Parameters for `run_command`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandParams {
    /// Shell command string to execute.
    pub command: String,
    /// Optional workspace-relative working directory.
    pub workdir: Option<String>,
    /// Optional per-command timeout override in seconds.
    pub timeout_secs: Option<u64>,
    /// Request running this single command outside the sandbox.
    #[serde(default)]
    pub outside_sandbox: Option<bool>,
    /// Non-empty justification required when `outside_sandbox == Some(true)`.
    #[serde(default)]
    pub justification: Option<String>,
    /// Run command in the background and return a `command_id`.
    #[serde(default)]
    pub background: Option<bool>,
}

/// Whether a call asks for execution outside the sandbox.
///
/// A value that is neither a boolean nor null is treated as a request for the
/// stricter outside class; parameter decoding rejects it afterwards.
pub fn requests_outside_sandbox(input: &serde_json::Value) -> bool {
    let Some(object) = input.as_object() else {
        return true;
    };
    match object.get("outside_sandbox") {
        Some(serde_json::Value::Bool(value)) => *value,
        // A present non-boolean value, including null, is malformed and takes
        // the stricter class; decoding rejects it before execution.
        Some(_) => true,
        None => false,
    }
}

impl CommandParams {
    /// The justification when it is present and valid for an outside run.
    pub fn outside_justification(&self) -> Option<&str> {
        let text = self.justification.as_deref()?;
        (!text.trim().is_empty() && text.len() <= 1024 && !text.contains('\0')).then_some(text)
    }
}

/// Compile a user-supplied `find_files` glob pattern.
///
/// Returns `(matcher, has_slash)`. When `has_slash` is true, any leading `./`
/// prefix is stripped and the pattern matches paths relative to the search root;
/// otherwise the pattern matches only file basenames.
pub fn compile_user_glob(raw: &str, ignore_case: bool) -> Result<(GlobMatcher, bool), String> {
    if raw.is_empty() || raw.len() > 256 || raw.contains(['\0', '\r', '\n']) {
        return Err(
            "pattern must be a nonempty string of at most 256 bytes without NUL or newlines"
                .to_owned(),
        );
    }
    let has_slash = raw.contains('/');
    let effective = if has_slash {
        let mut trimmed = raw;
        while let Some(rest) = trimmed.strip_prefix("./") {
            trimmed = rest;
        }
        if trimmed.is_empty() {
            return Err("invalid glob pattern: empty after stripping './'".to_owned());
        }
        trimmed
    } else {
        raw
    };
    let glob = GlobBuilder::new(effective)
        .literal_separator(true)
        .case_insensitive(ignore_case)
        .backslash_escape(true)
        .build()
        .map_err(|err| format!("invalid glob pattern: {err}"))?;
    Ok((glob.compile_matcher(), has_slash))
}

/// Validated parameter variant decoded for a [`WorkspaceTool`].
#[derive(Clone)]
pub enum Params {
    /// `list_directory` parameters.
    List(ListParams),
    /// `read_file` parameters.
    Read(ReadParams),
    /// `search_text` parameters.
    Search(SearchParams),
    /// `find_files` parameters.
    Find(FindFilesParams),
    /// `write_file` parameters.
    Write(WriteParams),
    /// `edit_file` parameters.
    Edit(EditParams),
    /// `run_command` parameters.
    Command(CommandParams),
}

impl Params {
    /// Decode and strictly validate arguments for a standard workspace tool call.
    pub fn decode(
        kind: WorkspaceTool,
        input: &serde_json::Value,
        limits: &WorkspaceToolLimits,
        write_limits: &WriteToolLimits,
        command_settings: CommandSettings,
        workspace_root: Option<&Path>,
    ) -> Result<Self, Cow<'static, str>> {
        Self::decode_with_max_read_lines(
            kind,
            input,
            limits,
            write_limits,
            command_settings,
            workspace_root,
            2000,
        )
    }

    /// Decode and validate arguments for an internal read-only subcall without LLM line truncation.
    pub fn decode_subcall(
        kind: WorkspaceTool,
        input: &serde_json::Value,
        limits: &WorkspaceToolLimits,
        write_limits: &WriteToolLimits,
        command_settings: CommandSettings,
        workspace_root: Option<&Path>,
    ) -> Result<Self, Cow<'static, str>> {
        Self::decode_with_max_read_lines(
            kind,
            input,
            limits,
            write_limits,
            command_settings,
            workspace_root,
            usize::MAX,
        )
    }

    fn decode_with_max_read_lines(
        kind: WorkspaceTool,
        input: &serde_json::Value,
        limits: &WorkspaceToolLimits,
        write_limits: &WriteToolLimits,
        command_settings: CommandSettings,
        workspace_root: Option<&Path>,
        max_read_lines: usize,
    ) -> Result<Self, Cow<'static, str>> {
        let object = input
            .as_object()
            .ok_or(Cow::Borrowed("parameters must be an object"))?;
        let allowed: &[&str] = match kind {
            WorkspaceTool::ListDirectory => &["path", "limit"],
            WorkspaceTool::ReadFile => &["path", "start_line", "max_lines"],
            WorkspaceTool::SearchText => &[
                "path",
                "query",
                "max_matches",
                "regex",
                "ignore_case",
                "glob",
                "context_lines",
                "include_ignored",
            ],
            WorkspaceTool::FindFiles => &[
                "path",
                "pattern",
                "max_results",
                "max_depth",
                "ignore_case",
                "include_ignored",
            ],
            WorkspaceTool::WriteFile => &["path", "content"],
            WorkspaceTool::EditFile => &["path", "edits"],
            WorkspaceTool::RunCommand => &[
                "command",
                "workdir",
                "timeout_secs",
                "outside_sandbox",
                "justification",
                "background",
            ],
        };
        if object.len() > allowed.len() || object.keys().any(|key| !allowed.contains(&key.as_str()))
        {
            return Err(Cow::Borrowed("unknown tool parameter"));
        }
        for (key, value) in object {
            match key.as_str() {
                "path" if value.as_str().is_none_or(|v| v.len() > 4096) => {
                    return Err(Cow::Borrowed("path must be a bounded string"));
                }
                "query" if value.as_str().is_none_or(|v| v.len() > 1024) => {
                    return Err(Cow::Borrowed("query must be a bounded string"));
                }
                "content" if value.as_str().is_none() => {
                    return Err(Cow::Borrowed("content must be a string"));
                }
                "command" if value.as_str().is_none() => {
                    return Err(Cow::Borrowed("command must be a string"));
                }
                "workdir" if value.as_str().is_none() => {
                    return Err(Cow::Borrowed("workdir must be a string"));
                }
                "justification" if value.as_str().is_none() => {
                    return Err(Cow::Borrowed("justification must be a string"));
                }
                "outside_sandbox" if !matches!(value, serde_json::Value::Bool(_)) => {
                    return Err(Cow::Borrowed("outside_sandbox must be a boolean"));
                }
                "background" if !matches!(value, serde_json::Value::Bool(_)) => {
                    return Err(Cow::Borrowed("background must be a boolean"));
                }
                "regex" | "ignore_case" | "include_ignored"
                    if !matches!(value, serde_json::Value::Bool(_)) =>
                {
                    return Err(Cow::Borrowed("search switches must be booleans"));
                }
                "glob"
                    if value.as_str().is_none_or(|glob| {
                        glob.is_empty() || glob.len() > 256 || glob.contains('\0')
                    }) =>
                {
                    return Err(Cow::Borrowed(
                        "glob must be a nonempty string of at most 256 bytes without NUL",
                    ));
                }
                "pattern"
                    if value.as_str().is_none_or(|pattern| {
                        pattern.is_empty()
                            || pattern.len() > 256
                            || pattern.contains(['\0', '\r', '\n'])
                    }) =>
                {
                    return Err(Cow::Borrowed(
                        "pattern must be a nonempty string of at most 256 bytes without NUL or newlines",
                    ));
                }
                "context_lines" if value.as_u64().is_none_or(|lines| lines > 3) => {
                    return Err(Cow::Borrowed("context_lines must be between 0 and 3"));
                }
                "edits" if value.as_array().is_none() => {
                    return Err(Cow::Borrowed("edits must be an array"));
                }
                "path" | "query" | "content" | "edits" | "command" | "workdir"
                | "justification" | "outside_sandbox" | "background" | "regex" | "ignore_case"
                | "glob" | "pattern" | "include_ignored" => {}
                _ if value.as_u64().is_none() => {
                    return Err(Cow::Borrowed("limits must be positive integers"));
                }
                _ => {}
            }
        }
        let invalid = |_| Cow::Borrowed("invalid tool parameters");
        let mut params = match kind {
            WorkspaceTool::ListDirectory => {
                Self::List(ListParams::deserialize(input).map_err(invalid)?)
            }
            WorkspaceTool::ReadFile => Self::Read(ReadParams::deserialize(input).map_err(invalid)?),
            WorkspaceTool::SearchText => {
                Self::Search(SearchParams::deserialize(input).map_err(invalid)?)
            }
            WorkspaceTool::FindFiles => {
                Self::Find(FindFilesParams::deserialize(input).map_err(invalid)?)
            }
            WorkspaceTool::WriteFile => {
                Self::Write(WriteParams::deserialize(input).map_err(invalid)?)
            }
            WorkspaceTool::EditFile => Self::Edit(EditParams::deserialize(input).map_err(invalid)?),
            WorkspaceTool::RunCommand => {
                Self::Command(CommandParams::deserialize(input).map_err(invalid)?)
            }
        };
        let normalized_path = match &mut params {
            Self::List(p) => {
                p.path = Workspace::normalize_path_against_root(workspace_root, &p.path)?;
                Some(p.path.clone())
            }
            Self::Read(p) => {
                p.path = Workspace::normalize_path_against_root(workspace_root, &p.path)?;
                Some(p.path.clone())
            }
            Self::Search(p) => {
                p.path = Workspace::normalize_path_against_root(workspace_root, &p.path)?;
                Some(p.path.clone())
            }
            Self::Find(p) => {
                if let Some(raw) = p.path.as_deref() {
                    let norm = Workspace::normalize_path_against_root(workspace_root, raw)?;
                    p.path = Some(norm.clone());
                    Some(norm)
                } else {
                    Some(".".to_owned())
                }
            }
            Self::Write(p) => {
                p.path = Workspace::normalize_path_against_root(workspace_root, &p.path)?;
                Some(p.path.clone())
            }
            Self::Edit(p) => {
                p.path = Workspace::normalize_path_against_root(workspace_root, &p.path)?;
                Some(p.path.clone())
            }
            Self::Command(_) => None,
        };
        if let Some(rel_path) = &normalized_path {
            let components = Workspace::components(rel_path)
                .map_err(|_| Cow::Borrowed("invalid workspace-relative path"))?;
            if matches!(params, Self::Find(_))
                && let Some(vcs) = Workspace::vcs_metadata_component(&components)
            {
                return Err(Cow::Owned(format!(
                    "find_files does not search version-control metadata ({vcs})"
                )));
            }
        }
        let path = normalized_path.as_deref().unwrap_or("");
        match &mut params {
            Self::List(p)
                if p.limit
                    .is_some_and(|n| n == 0 || n > limits.max_directory_entries) =>
            {
                return Err(Cow::Borrowed("directory limit exceeds configured bound"));
            }
            Self::Read(p)
                if p.start_line == Some(0)
                    || p.max_lines.is_some_and(|n| n == 0 || n > max_read_lines) =>
            {
                return Err(Cow::Borrowed("line range exceeds configured bound"));
            }
            Self::Read(_) | Self::Write(_) | Self::Edit(_)
                if Workspace::components(path).is_ok_and(|p| p.is_empty()) =>
            {
                return Err(Cow::Borrowed("tool requires a file path"));
            }
            Self::Search(p)
                if p.query.is_empty()
                    || p.query.len() > 1024
                    || p.query.contains('\0')
                    || p.query.contains(['\r', '\n'])
                    || p.max_matches
                        .is_some_and(|n| n == 0 || n > limits.max_search_matches)
                    || p.context_lines.is_some_and(|lines| lines > 3) =>
            {
                return Err(Cow::Borrowed(
                    "search query, match limit or context lines exceed configured bounds",
                ));
            }
            Self::Find(p) => {
                if p.max_results
                    .is_some_and(|n| n == 0 || n > limits.max_search_matches)
                {
                    return Err(Cow::Owned(format!(
                        "max_results must be between 1 and {}",
                        limits.max_search_matches
                    )));
                }
                if p.max_depth
                    .is_some_and(|n| n == 0 || n > limits.max_search_depth)
                {
                    return Err(Cow::Owned(format!(
                        "max_depth must be between 1 and {}",
                        limits.max_search_depth
                    )));
                }
                if let Some(pattern) = p.pattern.as_deref() {
                    compile_user_glob(pattern, p.ignore_case.unwrap_or(false))
                        .map_err(Cow::Owned)?;
                }
            }
            Self::Write(p) => {
                if p.content.len() > write_limits.max_write_bytes {
                    return Err(Cow::Owned(format!(
                        "content size ({} bytes) exceeds maximum write size of {} bytes",
                        p.content.len(),
                        write_limits.max_write_bytes
                    )));
                }
            }
            Self::Command(p) => {
                if p.command.is_empty() || p.command.len() > 16 * 1024 || p.command.contains('\0') {
                    return Err(Cow::Borrowed(
                        "command must be nonempty, at most 16 KiB and contain no NUL",
                    ));
                }
                if let Some(workdir) = p.workdir.as_mut() {
                    if workdir.len() > 4096 {
                        return Err(Cow::Borrowed("workdir must be a bounded string"));
                    }
                    *workdir = Workspace::normalize_path_against_root(workspace_root, workdir)?;
                }
                if p.timeout_secs.is_some_and(|timeout| {
                    timeout == 0 || timeout > command_settings.max_timeout_secs
                }) {
                    return Err(Cow::Borrowed(
                        "timeout_secs exceeds the configured command bound",
                    ));
                }
                if let Some(text) = p.justification.as_deref()
                    && (text.len() > 1024 || text.contains('\0'))
                {
                    return Err(Cow::Borrowed(
                        "justification must be at most 1 KiB (UTF-8 bytes) without NUL",
                    ));
                }
                if p.outside_sandbox == Some(true) && p.outside_justification().is_none() {
                    return Err(Cow::Borrowed(
                        "outside_sandbox requires a nonempty justification of at most 1 KiB \
                         (UTF-8 bytes) without NUL",
                    ));
                }
            }
            Self::Edit(p) => {
                if p.edits.is_empty() {
                    return Err(Cow::Borrowed("edits must contain at least one replacement"));
                }
                if p.edits.len() > write_limits.max_edit_segments {
                    return Err(Cow::Owned(format!(
                        "edits count ({}) exceeds maximum allowed segments of {}",
                        p.edits.len(),
                        write_limits.max_edit_segments
                    )));
                }
            }
            _ => {}
        }
        Ok(params)
    }
}
