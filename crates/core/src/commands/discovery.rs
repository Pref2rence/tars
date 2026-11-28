use super::types::{
    CommandDiagnostic, CommandDiagnosticKind, CommandDiscovery, CommandScope, CustomCommand,
};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Maximum size in bytes accepted for a single custom command `.md` file (64 KiB).
pub const MAX_COMMAND_FILE_BYTES: usize = 64 * 1024;

/// Maximum total number of discovered custom commands across user and workspace scopes.
pub const MAX_CUSTOM_COMMANDS: usize = 128;

impl CommandDiscovery {
    /// Discovers custom Markdown slash commands from user and trusted workspace directories.
    ///
    /// Scans `<config_dir>/commands/` (`CommandScope::User`) first when `config_dir` is
    /// `Some`, then `<workspace_root>/.tars/commands/` (`CommandScope::Workspace`) ONLY when
    /// `workspace_trusted == true`. Workspace commands override user commands of the same name.
    /// Absent command roots are silently skipped.
    pub fn discover(
        config_dir: Option<&Path>,
        workspace_root: Option<&Path>,
        workspace_trusted: bool,
    ) -> Self {
        let mut discovery = Self::default();

        if let Some(cfg_dir) = config_dir {
            let user_root = cfg_dir.join("commands");
            scan_optional_commands_root(&user_root, CommandScope::User, &mut discovery);
        }

        if workspace_trusted && let Some(ws_root) = workspace_root {
            let ws_commands = ws_root.join(".tars").join("commands");
            scan_optional_commands_root(&ws_commands, CommandScope::Workspace, &mut discovery);
        }

        discovery
    }
}

fn scan_optional_commands_root(root: &Path, scope: CommandScope, discovery: &mut CommandDiscovery) {
    match fs::metadata(root) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: root.to_owned(),
                kind: CommandDiagnosticKind::DirectoryUnavailable,
                message: format!("failed to inspect commands directory: {error}"),
            });
            return;
        }
    }

    let canon_root = match fs::canonicalize(root) {
        Ok(path) => path,
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: root.to_owned(),
                kind: CommandDiagnosticKind::DirectoryUnavailable,
                message: format!("cannot open commands directory: {error}"),
            });
            return;
        }
    };

    match fs::metadata(&canon_root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: root.to_owned(),
                kind: CommandDiagnosticKind::DirectoryUnavailable,
                message: "commands path is not a directory".into(),
            });
            return;
        }
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: root.to_owned(),
                kind: CommandDiagnosticKind::DirectoryUnavailable,
                message: format!("cannot inspect commands directory: {error}"),
            });
            return;
        }
    }

    let entries = match read_sorted_dir(&canon_root) {
        Ok(entries) => entries,
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_root,
                kind: CommandDiagnosticKind::DirectoryUnavailable,
                message: format!("cannot read commands directory: {error}"),
            });
            return;
        }
    };

    for (entry_name, entry_path) in entries {
        let Some(name_str) = entry_name.to_str() else {
            discovery.diagnostics.push(CommandDiagnostic {
                path: entry_path,
                kind: CommandDiagnosticKind::InvalidName,
                message: "command entry name is not valid UTF-8".into(),
            });
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }

        let meta = match fs::metadata(&entry_path) {
            Ok(meta) => meta,
            Err(error) => {
                discovery.diagnostics.push(CommandDiagnostic {
                    path: entry_path,
                    kind: CommandDiagnosticKind::IoError,
                    message: format!("cannot inspect command entry: {error}"),
                });
                continue;
            }
        };

        if meta.is_dir() {
            if !is_valid_command_segment(name_str) {
                discovery.diagnostics.push(CommandDiagnostic {
                    path: entry_path,
                    kind: CommandDiagnosticKind::InvalidName,
                    message: format!(
                        "invalid command namespace {name_str:?}; expected [a-z0-9][a-z0-9_-]*"
                    ),
                });
                continue;
            }
            scan_namespace_dir(&canon_root, name_str, &entry_path, scope, discovery);
            continue;
        }

        if let Some(stem) = name_str.strip_suffix(".md") {
            if !is_valid_command_segment(stem) {
                discovery.diagnostics.push(CommandDiagnostic {
                    path: entry_path,
                    kind: CommandDiagnosticKind::InvalidName,
                    message: format!("invalid command name {stem:?}; expected [a-z0-9][a-z0-9_-]*"),
                });
                continue;
            }
            load_command_file(&canon_root, stem.to_owned(), &entry_path, scope, discovery);
        }
    }
}

fn scan_namespace_dir(
    canon_root: &Path,
    namespace: &str,
    ns_path: &Path,
    scope: CommandScope,
    discovery: &mut CommandDiscovery,
) {
    let canon_ns = match fs::canonicalize(ns_path) {
        Ok(path) => path,
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: ns_path.to_owned(),
                kind: CommandDiagnosticKind::IoError,
                message: format!("cannot resolve namespace directory: {error}"),
            });
            return;
        }
    };
    if !canon_ns.starts_with(canon_root) {
        discovery.diagnostics.push(CommandDiagnostic {
            path: ns_path.to_owned(),
            kind: CommandDiagnosticKind::SymlinkEscape,
            message: "command namespace symlink resolves outside commands directory".into(),
        });
        return;
    }

    let entries = match read_sorted_dir(&canon_ns) {
        Ok(entries) => entries,
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_ns,
                kind: CommandDiagnosticKind::IoError,
                message: format!("cannot read command namespace directory: {error}"),
            });
            return;
        }
    };

    for (child_name, child_path) in entries {
        let Some(child_str) = child_name.to_str() else {
            discovery.diagnostics.push(CommandDiagnostic {
                path: child_path,
                kind: CommandDiagnosticKind::InvalidName,
                message: "command file name is not valid UTF-8".into(),
            });
            continue;
        };
        if child_str.starts_with('.') {
            continue;
        }

        let meta = match fs::metadata(&child_path) {
            Ok(meta) => meta,
            Err(error) => {
                discovery.diagnostics.push(CommandDiagnostic {
                    path: child_path,
                    kind: CommandDiagnosticKind::IoError,
                    message: format!("cannot inspect command entry: {error}"),
                });
                continue;
            }
        };

        if meta.is_dir() {
            discovery.diagnostics.push(CommandDiagnostic {
                path: child_path,
                kind: CommandDiagnosticKind::InvalidName,
                message: "nested subdirectories deeper than one level are not supported".into(),
            });
            continue;
        }

        if let Some(stem) = child_str.strip_suffix(".md") {
            if !is_valid_command_segment(stem) {
                discovery.diagnostics.push(CommandDiagnostic {
                    path: child_path,
                    kind: CommandDiagnosticKind::InvalidName,
                    message: format!("invalid command name {stem:?}; expected [a-z0-9][a-z0-9_-]*"),
                });
                continue;
            }
            let cmd_name = format!("{namespace}:{stem}");
            load_command_file(canon_root, cmd_name, &child_path, scope, discovery);
        }
    }
}

fn load_command_file(
    canon_root: &Path,
    name: String,
    path: &Path,
    scope: CommandScope,
    discovery: &mut CommandDiscovery,
) {
    let canon_file = match fs::canonicalize(path) {
        Ok(canon) => canon,
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: path.to_owned(),
                kind: CommandDiagnosticKind::IoError,
                message: format!("cannot resolve command file: {error}"),
            });
            return;
        }
    };
    if !canon_file.starts_with(canon_root) {
        discovery.diagnostics.push(CommandDiagnostic {
            path: path.to_owned(),
            kind: CommandDiagnosticKind::SymlinkEscape,
            message: "command file symlink resolves outside commands directory".into(),
        });
        return;
    }

    match fs::metadata(&canon_file) {
        Ok(meta) if meta.is_file() => {
            if meta.len() > MAX_COMMAND_FILE_BYTES as u64 {
                discovery.diagnostics.push(CommandDiagnostic {
                    path: canon_file,
                    kind: CommandDiagnosticKind::TooLarge,
                    message: format!(
                        "command file exceeds maximum size of {MAX_COMMAND_FILE_BYTES} bytes"
                    ),
                });
                return;
            }
        }
        Ok(_) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_file,
                kind: CommandDiagnosticKind::IoError,
                message: "command path is not a regular file".into(),
            });
            return;
        }
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_file,
                kind: CommandDiagnosticKind::IoError,
                message: format!("cannot inspect command file: {error}"),
            });
            return;
        }
    }

    let file = match File::open(&canon_file) {
        Ok(file) => file,
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_file,
                kind: CommandDiagnosticKind::IoError,
                message: format!("cannot open command file: {error}"),
            });
            return;
        }
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_file,
                kind: CommandDiagnosticKind::IoError,
                message: "command path is not a regular file".into(),
            });
            return;
        }
        Err(error) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_file,
                kind: CommandDiagnosticKind::IoError,
                message: format!("cannot inspect open command file: {error}"),
            });
            return;
        }
    }

    let mut bytes = Vec::new();
    if let Err(error) = file
        .take((MAX_COMMAND_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
    {
        discovery.diagnostics.push(CommandDiagnostic {
            path: canon_file,
            kind: CommandDiagnosticKind::IoError,
            message: format!("failed to read command file: {error}"),
        });
        return;
    }
    if bytes.len() > MAX_COMMAND_FILE_BYTES {
        discovery.diagnostics.push(CommandDiagnostic {
            path: canon_file,
            kind: CommandDiagnosticKind::TooLarge,
            message: format!("command file exceeds maximum size of {MAX_COMMAND_FILE_BYTES} bytes"),
        });
        return;
    }

    let content = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_file,
                kind: CommandDiagnosticKind::InvalidUtf8,
                message: "command file is not valid UTF-8".into(),
            });
            return;
        }
    };

    let (description, argument_hint, body) = match parse_command_document(&content) {
        Ok(parsed) => parsed,
        Err(message) => {
            discovery.diagnostics.push(CommandDiagnostic {
                path: canon_file,
                kind: CommandDiagnosticKind::InvalidFrontmatter,
                message,
            });
            return;
        }
    };

    if !discovery.commands.contains_key(&name) && discovery.commands.len() >= MAX_CUSTOM_COMMANDS {
        discovery.diagnostics.push(CommandDiagnostic {
            path: canon_file,
            kind: CommandDiagnosticKind::LimitExceeded,
            message: format!(
                "custom command limit ({MAX_CUSTOM_COMMANDS}) reached; skipping '/{name}'"
            ),
        });
        return;
    }

    discovery.commands.insert(
        name.clone(),
        CustomCommand {
            name,
            description,
            argument_hint,
            scope,
            source_path: canon_file,
            body,
        },
    );
}

fn read_sorted_dir(dir: &Path) -> io::Result<Vec<(OsString, PathBuf)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        out.push((entry.file_name(), entry.path()));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn is_valid_command_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && rest
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn parse_command_document(
    content: &str,
) -> Result<(Option<String>, Option<String>, String), String> {
    let trimmed_bom = content.strip_prefix('\u{feff}').unwrap_or(content);
    let Some((fm_text, body)) = split_optional_frontmatter(trimmed_bom)? else {
        return Ok((None, None, trimmed_bom.to_owned()));
    };
    let (description, argument_hint) = parse_frontmatter_fields(fm_text)?;
    Ok((description, argument_hint, body.to_owned()))
}

fn split_optional_frontmatter(content: &str) -> Result<Option<(&str, &str)>, String> {
    let mut lines = content.split_inclusive('\n');
    let Some(first_line) = lines.next() else {
        return Ok(None);
    };
    if first_line.trim_end_matches(['\r', '\n', ' ', '\t']) != "---" {
        return Ok(None);
    }
    let mut offset = first_line.len();
    let fm_start = offset;
    for line in lines {
        if line.trim_end_matches(['\r', '\n', ' ', '\t']) == "---" {
            let fm_end = offset;
            let body_start = offset + line.len();
            return Ok(Some((&content[fm_start..fm_end], &content[body_start..])));
        }
        offset += line.len();
    }
    Err("unterminated YAML frontmatter; missing closing ---".into())
}

fn parse_frontmatter_fields(fm: &str) -> Result<(Option<String>, Option<String>), String> {
    let lines: Vec<&str> = fm
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut description: Option<Option<String>> = None;
    let mut argument_hint: Option<Option<String>> = None;
    let mut idx = 0usize;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') || line.starts_with('-') {
            return Err(format!(
                "unexpected indented or list line in frontmatter: line {}",
                idx + 2
            ));
        }
        let Some((raw_key, raw_rest)) = line.split_once(':') else {
            return Err(format!(
                "expected key: value in frontmatter: line {}",
                idx + 2
            ));
        };
        let key = raw_key.trim();
        if key.is_empty() {
            return Err(format!("empty frontmatter key at line {}", idx + 2));
        }

        idx += 1;
        let (value, next_idx) = parse_yaml_scalar(raw_rest, &lines, idx, key == "description")?;
        idx = next_idx;

        match key {
            "description" => {
                if description.is_some() {
                    return Err("duplicate frontmatter key 'description'".into());
                }
                description = Some(normalize_optional_scalar(value));
            }
            "argument-hint" => {
                if argument_hint.is_some() {
                    return Err("duplicate frontmatter key 'argument-hint'".into());
                }
                argument_hint = Some(normalize_optional_scalar(value));
            }
            _ => {}
        }
    }

    Ok((description.flatten(), argument_hint.flatten()))
}

fn normalize_optional_scalar(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn parse_yaml_scalar(
    raw_rest: &str,
    lines: &[&str],
    mut idx: usize,
    allow_unquoted_colon_fallback: bool,
) -> Result<(Option<String>, usize), String> {
    let trimmed = raw_rest.trim();

    if trimmed.is_empty() || trimmed.starts_with('#') {
        while idx < lines.len() {
            let next = lines[idx];
            if next.trim().is_empty() || next.trim_start().starts_with('#') {
                idx += 1;
                continue;
            }
            if next.starts_with(' ')
                || next.starts_with('\t')
                || next.starts_with("- ")
                || next == "-"
            {
                idx += 1;
                continue;
            }
            break;
        }
        return Ok((None, idx));
    }

    if trimmed.starts_with('"') {
        let parsed = parse_double_quoted(trimmed)?;
        return Ok((Some(parsed), idx));
    }

    if trimmed.starts_with('\'') {
        let parsed = parse_single_quoted(trimmed)?;
        return Ok((Some(parsed), idx));
    }

    let mut parts = vec![trimmed.to_owned()];
    while idx < lines.len() {
        let next = lines[idx];
        if next.trim().is_empty() {
            break;
        }
        if next.starts_with(' ') || next.starts_with('\t') {
            parts.push(next.trim().to_owned());
            idx += 1;
        } else {
            break;
        }
    }
    let combined = parts.join(" ");
    if !allow_unquoted_colon_fallback && let Some((before, _)) = combined.split_once(" #") {
        return Ok((Some(before.trim_end().to_owned()), idx));
    }
    Ok((Some(combined), idx))
}

fn parse_double_quoted(input: &str) -> Result<String, String> {
    let mut chars = input.chars();
    if chars.next() != Some('"') {
        return Err("missing opening quote".into());
    }
    let mut out = String::new();
    let mut closed = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                closed = true;
                break;
            }
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err("unterminated escape in double-quoted string".into()),
            },
            other => out.push(other),
        }
    }
    if !closed {
        return Err("unterminated double-quoted string".into());
    }
    let rest: String = chars.collect();
    let rest_trimmed = rest.trim();
    if !rest_trimmed.is_empty() && !rest_trimmed.starts_with('#') {
        return Err("unexpected trailing characters after closing quote".into());
    }
    Ok(out)
}

fn parse_single_quoted(input: &str) -> Result<String, String> {
    let mut chars = input.chars().peekable();
    if chars.next() != Some('\'') {
        return Err("missing opening quote".into());
    }
    let mut out = String::new();
    let mut closed = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                closed = true;
                break;
            }
        } else {
            out.push(c);
        }
    }
    if !closed {
        return Err("unterminated single-quoted string".into());
    }
    let rest: String = chars.collect();
    let rest_trimmed = rest.trim();
    if !rest_trimmed.is_empty() && !rest_trimmed.starts_with('#') {
        return Err("unexpected trailing characters after closing quote".into());
    }
    Ok(out)
}
