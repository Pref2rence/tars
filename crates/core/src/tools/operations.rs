// Workspace tools run only on Unix; elsewhere this code is compiled but unused.
#![cfg_attr(not(unix), allow(dead_code, unused_imports, unused_variables))]
use super::compute_diff;
use super::execute::{PreparedWrite, StagedCheckpointFile};
use super::lifecycle::WriteTargetKey;
use super::parameters::{EditParams, EditSegment, ListParams, Params, ReadParams, WriteParams};
use super::resources::Counters;
use crate::definition::{WorkspaceTool, WorkspaceToolLimits, WriteToolLimits};
use crate::policy::WriteAction;
use crate::workspace::{FileIdentity, FileVersion, Workspace, WorkspaceError};
use causa::kernel::{CallControl, ControlError, ToolResultStatus};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex, atomic::Ordering};
use tokio_util::sync::CancellationToken;

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
use super::execute::TestGate;

pub(crate) struct OperationControl {
    pub call: CallControl,
    pub dropstop: CancellationToken,
    pub counters: Arc<Counters>,
    pub host_counters: Arc<Counters>,
}
impl OperationControl {
    pub fn check(&self) -> Result<(), OperationError> {
        if self.dropstop.is_cancelled() {
            return Err(OperationError::Control(ControlError::Cancelled));
        }
        self.call.check().map_err(OperationError::Control)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum OperationError {
    #[error("{0}")]
    Access(#[from] WorkspaceError),
    #[error("{0}")]
    Control(#[from] ControlError),
    #[error(
        "file content is binary or invalid UTF-8 (supported image formats: PNG, JPEG, GIF, WebP)"
    )]
    UnsupportedContent,
    #[error("{0}")]
    Rejected(String),
    #[error("{0}")]
    Failed(String),
}
impl OperationError {
    pub fn status(&self) -> ToolResultStatus {
        match self {
            Self::Access(WorkspaceError::InvalidPath | WorkspaceError::Forbidden) => {
                ToolResultStatus::Rejected
            }
            Self::Control(ControlError::Cancelled) => ToolResultStatus::Cancelled,
            Self::Control(ControlError::TimedOut) => ToolResultStatus::TimedOut,
            Self::Rejected(_) => ToolResultStatus::Rejected,
            Self::Failed(_) => ToolResultStatus::Failed,
            _ => ToolResultStatus::Failed,
        }
    }
}

pub(crate) fn run(
    workspace: &Workspace,
    params: &Params,
    limits: &WorkspaceToolLimits,
    write_limits: &WriteToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    control: &OperationControl,
    #[cfg(test)] write_gate: &Mutex<Option<Arc<TestGate>>>,
) -> Result<Value, OperationError> {
    control.check()?;
    #[cfg(unix)]
    match params {
        Params::List(p) => list(workspace, p, limits, control),
        Params::Read(p) => read_with_default_lines(
            workspace,
            p,
            limits,
            observations,
            1000,
            None,
            false,
            control,
        )
        .map(|(content, _)| content),
        Params::Search(_) => Err(OperationError::Rejected(
            "search_text must use the sandboxed search executor".into(),
        )),
        Params::Find(p) => super::find::find_files(workspace, p, limits, control),
        Params::Write(p) => write_operation(
            workspace,
            p,
            limits,
            write_limits,
            observations,
            control,
            #[cfg(test)]
            write_gate,
        ),
        Params::Edit(p) => edit_operation(
            workspace,
            p,
            limits,
            write_limits,
            observations,
            control,
            #[cfg(test)]
            write_gate,
        ),
        Params::Command(_) => Err(OperationError::Rejected(
            "run_command must use the sandboxed command executor".into(),
        )),
    }
    #[cfg(not(unix))]
    {
        let _ = (
            workspace,
            params,
            limits,
            write_limits,
            observations,
            control,
        );
        Err(WorkspaceError::UnsupportedPlatform.into())
    }
}

/// Execute a read-only filesystem operation (`list_directory`, `read_file`, or
/// `find_files`) with an explicit default line cap for `read_file`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_readonly(
    workspace: &Workspace,
    params: &Params,
    limits: &WorkspaceToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    default_read_lines: usize,
    media_vault: Option<&crate::media::MediaVault>,
    allow_media: bool,
    control: &OperationControl,
) -> Result<(Value, Vec<causa::kernel::MediaRef>), OperationError> {
    control.check()?;
    #[cfg(unix)]
    match params {
        Params::List(p) => list(workspace, p, limits, control).map(|v| (v, Vec::new())),
        Params::Read(p) => read_with_default_lines(
            workspace,
            p,
            limits,
            observations,
            default_read_lines,
            media_vault,
            allow_media,
            control,
        ),
        Params::Find(p) => {
            super::find::find_files(workspace, p, limits, control).map(|v| (v, Vec::new()))
        }
        _ => Err(OperationError::Rejected(
            "only read-only filesystem operations are allowed".into(),
        )),
    }
    #[cfg(not(unix))]
    {
        let _ = (
            workspace,
            params,
            limits,
            observations,
            default_read_lines,
            media_vault,
            allow_media,
            control,
        );
        Err(WorkspaceError::UnsupportedPlatform.into())
    }
}

fn fits(value: &Value, limit: usize) -> bool {
    serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= limit.saturating_sub(1024))
}

#[cfg(unix)]
fn is_crlf(content: &str) -> bool {
    let bytes = content.as_bytes();
    let has_crlf = bytes.windows(2).any(|w| w == b"\r\n");
    if !has_crlf {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn normalize_lone_lf_to_crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut prev = '\0';
    for ch in s.chars() {
        if ch == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(ch);
        prev = ch;
    }
    out
}

#[cfg(unix)]
fn list(
    workspace: &Workspace,
    p: &ListParams,
    limits: &WorkspaceToolLimits,
    control: &OperationControl,
) -> Result<Value, OperationError> {
    use rustix::fs::{Dir, FileType};
    let fd = workspace.directory(&p.path)?;
    let mut dir = Dir::new(fd).map_err(crate::workspace::map_errno)?;
    let limit = p.limit.unwrap_or(limits.max_directory_entries);
    let mut output = json!({"path":p.path,"entries":[],"truncated":false,"limit_reason":null});
    let mut count = 0;
    while let Some(entry) = dir.read() {
        control.check()?;
        let entry = entry.map_err(crate::workspace::map_errno)?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        if count == limit {
            output["truncated"] = json!(true);
            output["limit_reason"] = json!("directory_entries");
            break;
        }
        let name = match name.to_str() {
            Ok(name) => name,
            Err(_) => {
                output["truncated"] = json!(true);
                output["limit_reason"] = json!("non_utf8_entry");
                break;
            }
        };
        let kind = match entry.file_type() {
            FileType::RegularFile => "file",
            FileType::Directory => "directory",
            FileType::Symlink => "symlink",
            _ => "other",
        };
        let entries = output["entries"].as_array_mut().expect("entries array");
        entries.push(json!({"name":name,"type":kind}));
        if !fits(&output, limits.max_output_bytes) {
            output["entries"]
                .as_array_mut()
                .expect("entries array")
                .pop();
            output["truncated"] = json!(true);
            output["limit_reason"] = json!("output_bytes");
            break;
        }
        count += 1;
    }
    Ok(output)
}

fn read_bounded_chunks(
    file: &mut std::fs::File,
    bytes: &mut Vec<u8>,
    max_bytes: usize,
    control: &OperationControl,
    scanned: &mut usize,
) -> Result<bool, OperationError> {
    let mut buffer = [0_u8; 8192];
    let mut eof = false;
    while bytes.len() < max_bytes {
        control.check()?;
        let count = file
            .read(&mut buffer[..(max_bytes - bytes.len()).min(8192)])
            .map_err(WorkspaceError::Io)?;
        control.counters.bytes.fetch_add(count, Ordering::Relaxed);
        control
            .host_counters
            .bytes
            .fetch_add(count, Ordering::Relaxed);
        *scanned += count;
        if count == 0 {
            eof = true;
            break;
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    control.check()?;
    Ok(eof)
}

fn bounded_text_from_prefix(
    mut file: std::fs::File,
    mut bytes: Vec<u8>,
    mut eof: bool,
    max_bytes: usize,
    control: &OperationControl,
    scanned: &mut usize,
) -> Result<(String, usize, bool), OperationError> {
    if !eof && bytes.len() < max_bytes {
        eof = read_bounded_chunks(&mut file, &mut bytes, max_bytes, control, scanned)?;
    }
    let count = bytes.len();
    if bytes.contains(&0) {
        return Err(OperationError::UnsupportedContent);
    }
    if let Err(error) = std::str::from_utf8(&bytes) {
        // A scan limit may bisect the final scalar, but never masks an invalid interior byte.
        if !eof && error.error_len().is_none() {
            bytes.truncate(error.valid_up_to());
        } else {
            return Err(OperationError::UnsupportedContent);
        }
    }
    Ok((
        String::from_utf8(bytes).map_err(|_| OperationError::UnsupportedContent)?,
        count,
        !eof,
    ))
}

/// Exact byte length of `ch` inside a serialized `serde_json` string literal.
pub(crate) fn json_escaped_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn read_image_response(
    mut file: std::fs::File,
    stat: &rustix::fs::Stat,
    mut bytes: Vec<u8>,
    eof: bool,
    p: &ReadParams,
    detected_mime: &'static str,
    media_vault: Option<&crate::media::MediaVault>,
    allow_media: bool,
    control: &OperationControl,
    scanned: &mut usize,
) -> Result<(Value, Vec<causa::kernel::MediaRef>), OperationError> {
    if !allow_media {
        return Err(OperationError::Rejected(format!(
            "read_file cannot return image '{}' ({detected_mime}) inside run_code; call read_file directly instead",
            p.path
        )));
    }
    if p.start_line.is_some_and(|start| start > 1) {
        return Err(OperationError::Rejected(
            "start_line > 1 is only valid for text files; omit start_line to view an image".into(),
        ));
    }
    let Some(vault) = media_vault else {
        return Err(OperationError::Failed(
            "media vault is not available for image reading".into(),
        ));
    };
    let declared_size = u64::try_from(stat.st_size).unwrap_or(u64::MAX);
    if declared_size > crate::media::MAX_IMAGE_BYTES as u64 {
        return Err(OperationError::Failed(
            crate::media::MediaError::FileTooLarge {
                size_bytes: declared_size,
                max_bytes: crate::media::MAX_IMAGE_BYTES,
            }
            .to_string(),
        ));
    }
    if !eof {
        let cap = crate::media::MAX_IMAGE_BYTES + 1;
        read_bounded_chunks(&mut file, &mut bytes, cap, control, scanned)?;
    }
    let prepared = crate::media::prepare_image_from_bytes(bytes, Some(&p.path))
        .map_err(|err| OperationError::Failed(err.to_string()))?;
    let media_ref = vault
        .insert_one(&prepared)
        .map_err(|err| OperationError::Failed(err.to_string()))?;
    let output = json!({
        "path": p.path,
        "kind": "image",
        "media_type": prepared.media_type,
        "size_bytes": prepared.size_bytes,
        "reference": prepared.reference,
        "truncated": false,
    });
    Ok((output, vec![media_ref]))
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn read_with_default_lines(
    workspace: &Workspace,
    p: &ReadParams,
    limits: &WorkspaceToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    default_max_lines: usize,
    media_vault: Option<&crate::media::MediaVault>,
    allow_media: bool,
    control: &OperationControl,
) -> Result<(Value, Vec<causa::kernel::MediaRef>), OperationError> {
    let mut file = workspace.file(&p.path)?;
    let stat = rustix::fs::fstat(&file).map_err(crate::workspace::map_errno)?;
    let mut scanned = 0;
    let probe_limit = limits.max_file_scan_bytes.min(12);
    let mut probe = Vec::with_capacity(probe_limit);
    let probe_eof = if probe_limit > 0 {
        read_bounded_chunks(&mut file, &mut probe, probe_limit, control, &mut scanned)?
    } else {
        false
    };
    if let Some(detected_mime) = crate::media::detect_image_mime(&probe) {
        return read_image_response(
            file,
            &stat,
            probe,
            probe_eof,
            p,
            detected_mime,
            media_vault,
            allow_media,
            control,
            &mut scanned,
        );
    }
    let (text, _, scan_limited) = bounded_text_from_prefix(
        file,
        probe,
        probe_eof,
        limits.max_file_scan_bytes,
        control,
        &mut scanned,
    )?;
    let version = FileVersion::from_stat_and_content(&stat, text.as_bytes());
    let start = p.start_line.unwrap_or(1);
    let max_lines = p.max_lines.unwrap_or(default_max_lines);
    let mut output = json!({"path":p.path,"start_line":start,"end_line":null,"text":"","scanned_bytes":scanned,"truncated":scan_limited,"limit_reason":if scan_limited { Some("file_scan_bytes") } else { None }});
    let path_escaped_bytes: usize = p.path.chars().map(json_escaped_len).sum();
    let content_budget = limits
        .max_output_bytes
        .saturating_sub(1024 + path_escaped_bytes);
    let mut content = String::new();
    let mut content_escaped_bytes = 0usize;
    let mut lines = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        control.check()?;
        if index < start - 1 {
            continue;
        }
        if lines == max_lines {
            output["truncated"] = json!(true);
            output["limit_reason"] = json!("max_lines");
            break;
        }
        // A full long line is never copied into the output candidate. Scalar appends
        // are charged the exact serde_json string-escaping byte length before pushing.
        let mut shortened = false;
        for character in line.chars() {
            let escaped_len = json_escaped_len(character);
            if content_escaped_bytes + escaped_len > content_budget {
                shortened = true;
                break;
            }
            content.push(character);
            content_escaped_bytes += escaped_len;
        }
        lines += 1;
        output["end_line"] = json!(index + 1);
        if shortened {
            output["truncated"] = json!(true);
            output["limit_reason"] = json!("output_bytes");
            break;
        }
    }
    output["text"] = json!(content);
    if !scan_limited {
        observations
            .lock()
            .unwrap()
            .insert(version.identity(), version);
    }
    Ok((output, Vec::new()))
}

/// Refuse writes into version-control metadata in every permission mode.
///
/// Hooks and configuration there run outside the sandbox the next time the
/// user runs the tool, so an auto-approved write would escape it.
#[cfg(unix)]
fn reject_vcs_metadata(tool: &str, components: &[String]) -> Result<(), OperationError> {
    match Workspace::vcs_metadata_component(components) {
        Some(name) => Err(OperationError::Rejected(format!(
            "{tool} cannot write inside version-control metadata ({name})"
        ))),
        None => Ok(()),
    }
}

/// Refuse writes into workspace-private `.tars/` or an in-workspace session store.
///
/// Both remain read-only to write tools in every permission mode, before
/// read-before-write checks and confirmation prompts.
#[cfg(unix)]
fn reject_protected_workspace_paths(
    tool: &str,
    components: &[String],
    protected_storage: Option<&super::execute::ProtectedStorage>,
) -> Result<(), OperationError> {
    if components
        .first()
        .is_some_and(|name| name.eq_ignore_ascii_case(".tars"))
    {
        return Err(OperationError::Rejected(format!(
            "{tool} cannot write inside .tars directory"
        )));
    }
    if protected_storage.is_some_and(|storage| storage.contains_components(components)) {
        return Err(OperationError::Rejected(format!(
            "{tool} cannot write inside the session store directory"
        )));
    }
    Ok(())
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub(super) fn precheck_write(
    workspace: &Workspace,
    p: &WriteParams,
    limits: &WorkspaceToolLimits,
    write_limits: &WriteToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    seen_write_targets: &HashSet<WriteTargetKey>,
    protected_storage: Option<&super::execute::ProtectedStorage>,
    control: &OperationControl,
) -> Result<PreparedWrite, OperationError> {
    control.check()?;
    let tool_name = WorkspaceTool::WriteFile.name();
    let components = Workspace::components(&p.path)?;
    if components.is_empty() {
        return Err(OperationError::Rejected(format!(
            "{tool_name} requires a file path"
        )));
    }
    reject_vcs_metadata(tool_name, &components)?;
    reject_protected_workspace_paths(tool_name, &components, protected_storage)?;
    let parent_components: Vec<String> = components[..components.len() - 1]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let file_name = components[components.len() - 1].to_string();

    if p.content.len() > write_limits.max_write_bytes {
        return Err(OperationError::Rejected(format!(
            "content size ({} bytes) exceeds maximum write size of {} bytes",
            p.content.len(),
            write_limits.max_write_bytes
        )));
    }

    let parent_dir_opt = match workspace.parent_directory(&parent_components) {
        Ok(parent_dir) => Some(parent_dir),
        Err(WorkspaceError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(OperationError::Access(err)),
    };

    let existing_target = match parent_dir_opt {
        Some(parent_dir) => match workspace.child_file(&parent_dir, &file_name) {
            Ok(file) => Some((parent_dir, file)),
            Err(WorkspaceError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(OperationError::Access(err)),
        },
        None => None,
    };

    let (
        target_key,
        original_text,
        original_bytes,
        pre_sha256,
        final_content,
        action,
        existing_mode,
        expected_version,
    ) = if let Some((_parent_dir, target_file)) = existing_target {
        let stat = rustix::fs::fstat(&target_file).map_err(crate::workspace::map_errno)?;
        let identity = crate::workspace::file_identity_from_stat(&stat);
        let target_key = WriteTargetKey::Existing(identity);
        if seen_write_targets.contains(&target_key) {
            return Err(OperationError::Rejected(
                "the same file can only be modified once in a single batch".into(),
            ));
        }
        let recorded_version = {
            let obs = observations.lock().unwrap();
            obs.get(&identity).copied()
        };
        let Some(recorded_version) = recorded_version else {
            return Err(OperationError::Rejected(format!(
                "file '{}' ({} bytes) already exists and must be read with read_file before overwriting (if inspected via run_command, read it once with read_file first)",
                p.path, stat.st_size
            )));
        };

        if (stat.st_size as usize) > limits.max_file_scan_bytes {
            return Err(OperationError::Rejected(format!(
                "file '{}' size ({} bytes) exceeds maximum readable size of {} bytes and cannot be edited",
                p.path, stat.st_size, limits.max_file_scan_bytes
            )));
        }
        if (stat.st_size as usize) > write_limits.max_edit_file_bytes {
            return Err(OperationError::Rejected(format!(
                "file '{}' size ({} bytes) exceeds maximum editable size of {} bytes",
                p.path, stat.st_size, write_limits.max_edit_file_bytes
            )));
        }

        let mut original_bytes = Vec::new();
        target_file
            .take(write_limits.max_edit_file_bytes as u64 + 1)
            .read_to_end(&mut original_bytes)
            .map_err(WorkspaceError::Io)?;
        if original_bytes.len() > write_limits.max_edit_file_bytes {
            return Err(OperationError::Rejected(format!(
                "file '{}' size ({} bytes) exceeds maximum editable size of {} bytes",
                p.path,
                original_bytes.len(),
                write_limits.max_edit_file_bytes
            )));
        }
        let original_text = String::from_utf8(original_bytes).map_err(|_| {
            OperationError::Rejected("file content is binary or invalid UTF-8".into())
        })?;
        let current_version = FileVersion::from_stat_and_content(&stat, original_text.as_bytes());
        if current_version != recorded_version {
            let lines = original_text.lines().count();
            return Err(OperationError::Rejected(format!(
                "file '{}' has changed externally since it was read (now {} bytes, {} lines); read it again with read_file before overwriting",
                p.path,
                original_text.len(),
                lines,
            )));
        }

        let final_content = if is_crlf(&original_text) {
            normalize_lone_lf_to_crlf(&p.content)
        } else {
            p.content.clone()
        };

        if final_content.len() > write_limits.max_write_bytes {
            return Err(OperationError::Rejected(format!(
                "content size ({} bytes) exceeds maximum write size of {} bytes",
                final_content.len(),
                write_limits.max_write_bytes
            )));
        }

        let pre_sha256 = sha256_hex(original_text.as_bytes());
        let raw_original = original_text.as_bytes().to_vec();
        (
            target_key,
            original_text,
            Some(raw_original),
            Some(pre_sha256),
            final_content,
            WriteAction::Updated,
            Some((stat.st_mode & 0o7777) as u32),
            Some(current_version),
        )
    } else {
        let target_key = WriteTargetKey::New {
            parent_components: parent_components.clone(),
            file_name: file_name.clone(),
        };
        if seen_write_targets.contains(&target_key) {
            return Err(OperationError::Rejected(
                "the same file can only be modified once in a single batch".into(),
            ));
        }
        (
            target_key,
            String::new(),
            None,
            None,
            p.content.clone(),
            WriteAction::Created,
            None,
            None,
        )
    };

    let diff_summary = compute_diff(&p.path, &original_text, &final_content);
    let bytes_written = final_content.len();
    let post_sha256 = sha256_hex(final_content.as_bytes());
    let rel_path = components.join("/");

    Ok(PreparedWrite {
        path: p.path.clone(),
        rel_path,
        target_key,
        expected_version,
        existing_mode,
        original_bytes,
        pre_sha256,
        post_sha256,
        final_content,
        diff: diff_summary.diff.clone(),
        diff_summary,
        action,
        parent_components,
        file_name,
        bytes_written,
    })
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub(super) fn precheck_edit(
    workspace: &Workspace,
    p: &EditParams,
    limits: &WorkspaceToolLimits,
    write_limits: &WriteToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    seen_write_targets: &HashSet<WriteTargetKey>,
    protected_storage: Option<&super::execute::ProtectedStorage>,
    control: &OperationControl,
) -> Result<PreparedWrite, OperationError> {
    control.check()?;
    let tool_name = WorkspaceTool::EditFile.name();
    let components = Workspace::components(&p.path)?;
    if components.is_empty() {
        return Err(OperationError::Rejected(format!(
            "{tool_name} requires a file path"
        )));
    }
    reject_vcs_metadata(tool_name, &components)?;
    reject_protected_workspace_paths(tool_name, &components, protected_storage)?;
    let parent_components: Vec<String> = components[..components.len() - 1]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let file_name = components[components.len() - 1].to_string();

    if p.edits.is_empty() {
        return Err(OperationError::Rejected(
            "edits must contain at least one replacement".into(),
        ));
    }
    if p.edits.len() > write_limits.max_edit_segments {
        return Err(OperationError::Rejected(format!(
            "edits count ({}) exceeds maximum allowed segments of {}",
            p.edits.len(),
            write_limits.max_edit_segments
        )));
    }

    let parent_dir = match workspace.parent_directory(&parent_components) {
        Ok(dir) => dir,
        Err(WorkspaceError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(OperationError::Rejected(format!(
                "file '{}' does not exist or has changed since it was read; read it with read_file before editing",
                p.path
            )));
        }
        Err(err) => return Err(OperationError::Access(err)),
    };

    let target_file = match workspace.child_file(&parent_dir, &file_name) {
        Ok(file) => file,
        Err(WorkspaceError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(OperationError::Rejected(format!(
                "file '{}' does not exist or has changed since it was read; read it with read_file before editing",
                p.path
            )));
        }
        Err(err) => return Err(OperationError::Access(err)),
    };

    let stat = rustix::fs::fstat(&target_file).map_err(crate::workspace::map_errno)?;
    let identity = crate::workspace::file_identity_from_stat(&stat);
    let target_key = WriteTargetKey::Existing(identity);
    if seen_write_targets.contains(&target_key) {
        return Err(OperationError::Rejected(
            "the same file can only be modified once in a single batch".into(),
        ));
    }

    let recorded_version = {
        let obs = observations.lock().unwrap();
        obs.get(&identity).copied()
    };
    let Some(recorded_version) = recorded_version else {
        return Err(OperationError::Rejected(format!(
            "file '{}' ({} bytes) must be read with read_file before editing (if modified or created by run_command, read its latest contents with read_file first)",
            p.path, stat.st_size
        )));
    };

    if (stat.st_size as usize) > limits.max_file_scan_bytes {
        return Err(OperationError::Rejected(format!(
            "file '{}' size ({} bytes) exceeds maximum readable size of {} bytes and cannot be edited",
            p.path, stat.st_size, limits.max_file_scan_bytes
        )));
    }
    if (stat.st_size as usize) > write_limits.max_edit_file_bytes {
        return Err(OperationError::Rejected(format!(
            "file '{}' size ({} bytes) exceeds maximum editable size of {} bytes",
            p.path, stat.st_size, write_limits.max_edit_file_bytes
        )));
    }

    let mut original_bytes = Vec::new();
    target_file
        .take(write_limits.max_edit_file_bytes as u64 + 1)
        .read_to_end(&mut original_bytes)
        .map_err(WorkspaceError::Io)?;
    if original_bytes.len() > write_limits.max_edit_file_bytes {
        return Err(OperationError::Rejected(format!(
            "file '{}' size ({} bytes) exceeds maximum editable size of {} bytes",
            p.path,
            original_bytes.len(),
            write_limits.max_edit_file_bytes
        )));
    }
    let original_text = String::from_utf8(original_bytes)
        .map_err(|_| OperationError::Rejected("file content is binary or invalid UTF-8".into()))?;
    let current_version = FileVersion::from_stat_and_content(&stat, original_text.as_bytes());
    if current_version != recorded_version {
        let lines = original_text.lines().count();
        return Err(OperationError::Rejected(format!(
            "file '{}' has changed externally since it was read (now {} bytes, {} lines); read it again with read_file before editing",
            p.path,
            original_text.len(),
            lines,
        )));
    }

    let is_crlf_file = is_crlf(&original_text);
    let edits: Vec<EditSegment> = if is_crlf_file {
        p.edits
            .iter()
            .map(|e| EditSegment {
                old_text: normalize_lone_lf_to_crlf(&e.old_text),
                new_text: normalize_lone_lf_to_crlf(&e.new_text),
            })
            .collect()
    } else {
        p.edits.clone()
    };

    struct ReplacementMatch {
        index: usize,
        start: usize,
        end: usize,
        new_text: String,
    }

    let mut matches = Vec::with_capacity(edits.len());
    for (i, edit) in edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(OperationError::Rejected(format!(
                "edits[{}]: old_text must not be empty",
                i
            )));
        }
        if edit.old_text == edit.new_text {
            return Err(OperationError::Rejected(format!(
                "edits[{}]: old_text and new_text are identical",
                i
            )));
        }
        let occurrences: Vec<usize> = original_text
            .match_indices(&edit.old_text)
            .map(|(idx, _)| idx)
            .collect();
        if occurrences.is_empty() {
            return Err(OperationError::Rejected(format!(
                "edits[{}]: old_text not found in file",
                i
            )));
        }
        if occurrences.len() > 1 {
            return Err(OperationError::Rejected(format!(
                "edits[{}]: old_text matches multiple locations ({}) in file",
                i,
                occurrences.len()
            )));
        }
        let start = occurrences[0];
        let end = start + edit.old_text.len();
        matches.push(ReplacementMatch {
            index: i,
            start,
            end,
            new_text: edit.new_text.clone(),
        });
    }

    for a in 0..matches.len() {
        for b in (a + 1)..matches.len() {
            let m1 = &matches[a];
            let m2 = &matches[b];
            if m1.start < m2.end && m2.start < m1.end {
                let (first, second) = if m1.index < m2.index {
                    (m1.index, m2.index)
                } else {
                    (m2.index, m1.index)
                };
                return Err(OperationError::Rejected(format!(
                    "edits[{}] and edits[{}]: replacement ranges overlap",
                    first, second
                )));
            }
        }
    }

    matches.sort_by_key(|m| m.start);
    let mut new_content = String::with_capacity(original_text.len());
    let mut last_offset = 0;
    for m in &matches {
        new_content.push_str(&original_text[last_offset..m.start]);
        new_content.push_str(&m.new_text);
        last_offset = m.end;
    }
    new_content.push_str(&original_text[last_offset..]);

    if new_content.len() > write_limits.max_write_bytes {
        return Err(OperationError::Rejected(format!(
            "new content size ({} bytes) exceeds maximum write size of {} bytes",
            new_content.len(),
            write_limits.max_write_bytes
        )));
    }

    let diff_summary = compute_diff(&p.path, &original_text, &new_content);
    let bytes_written = new_content.len();
    let pre_sha256 = sha256_hex(original_text.as_bytes());
    let post_sha256 = sha256_hex(new_content.as_bytes());
    let raw_original = original_text.into_bytes();
    let rel_path = components.join("/");

    Ok(PreparedWrite {
        path: p.path.clone(),
        rel_path,
        target_key,
        expected_version: Some(current_version),
        existing_mode: Some((stat.st_mode & 0o7777) as u32),
        original_bytes: Some(raw_original),
        pre_sha256: Some(pre_sha256),
        post_sha256,
        final_content: new_content,
        diff: diff_summary.diff.clone(),
        diff_summary,
        action: WriteAction::Updated,
        parent_components,
        file_name,
        bytes_written,
    })
}

#[cfg(unix)]
pub(super) fn execute_prepared_write(
    workspace: &Workspace,
    prepared: &PreparedWrite,
    write_limits: &WriteToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    staged_checkpoints: Option<&Mutex<Vec<StagedCheckpointFile>>>,
    control: &OperationControl,
    #[cfg(test)] write_gate: &Mutex<Option<Arc<TestGate>>>,
) -> Result<Value, OperationError> {
    control.check()?;

    let parent_dir = workspace.ensure_parent_directory(&prepared.parent_components)?;

    if let Some(expected_version) = prepared.expected_version {
        let target_file = match workspace.child_file(&parent_dir, &prepared.file_name) {
            Ok(file) => file,
            Err(WorkspaceError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(OperationError::Failed(
                    "file changed after confirmation".into(),
                ));
            }
            Err(err) => return Err(OperationError::Access(err)),
        };
        let stat = rustix::fs::fstat(&target_file).map_err(crate::workspace::map_errno)?;
        let mut original_bytes = Vec::new();
        // The confirmation check must not read a file that grew arbitrarily
        // after the precheck; one byte past the limit is enough to fail.
        target_file
            .take(write_limits.max_edit_file_bytes as u64 + 1)
            .read_to_end(&mut original_bytes)
            .map_err(WorkspaceError::Io)?;
        if original_bytes.len() > write_limits.max_edit_file_bytes {
            return Err(OperationError::Failed(
                "file changed after confirmation".into(),
            ));
        }
        let current_version = FileVersion::from_stat_and_content(&stat, &original_bytes);
        if current_version != expected_version {
            return Err(OperationError::Failed(
                "file changed after confirmation".into(),
            ));
        }
    } else {
        match workspace.child_file(&parent_dir, &prepared.file_name) {
            Ok(_) => {
                return Err(OperationError::Failed(
                    "target file already exists after confirmation".into(),
                ));
            }
            Err(WorkspaceError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(OperationError::Access(err)),
        }
    }

    let write_res = workspace.atomic_write(
        &parent_dir,
        &prepared.file_name,
        prepared.final_content.as_bytes(),
        prepared.existing_mode,
        prepared.expected_version,
        || {
            #[cfg(test)]
            if let Some(gate) = write_gate.lock().expect("write gate lock").clone() {
                gate.pause(false);
            }
            control.check()
        },
    );

    let new_version = match write_res {
        Ok(version) => version,
        Err(crate::workspace::AtomicWriteError::AlreadyExists) => {
            return Err(OperationError::Rejected(format!(
                "file '{}' already exists and must be read with read_file before overwriting",
                prepared.path
            )));
        }
        Err(crate::workspace::AtomicWriteError::TargetChanged) => {
            return Err(OperationError::Failed(
                "file changed after confirmation".into(),
            ));
        }
        Err(crate::workspace::AtomicWriteError::CancelledOrTimedOut(err)) => return Err(err),
        Err(crate::workspace::AtomicWriteError::Workspace(err)) => {
            return Err(OperationError::Access(err));
        }
    };

    control
        .counters
        .bytes
        .fetch_add(prepared.bytes_written, Ordering::Relaxed);
    control
        .host_counters
        .bytes
        .fetch_add(prepared.bytes_written, Ordering::Relaxed);

    {
        let mut obs = observations.lock().unwrap();
        let new_id = new_version.identity();
        if let Some(expected) = prepared.expected_version {
            let old_id = expected.identity();
            if old_id != new_id {
                obs.remove(&old_id);
            }
        }
        obs.insert(new_id, new_version);
    }

    if let Some(staging) = staged_checkpoints {
        let staged = StagedCheckpointFile {
            rel_path: prepared.rel_path.clone(),
            existed: prepared.action == WriteAction::Updated,
            file_mode: prepared.existing_mode,
            pre_sha256: prepared.pre_sha256.clone(),
            post_sha256: prepared.post_sha256.clone(),
            original_bytes: prepared.original_bytes.clone(),
            size_bytes: prepared.bytes_written,
        };
        super::execute::stage_checkpoint_file(staging, staged);
    }

    #[cfg(test)]
    if let Some(gate) = write_gate.lock().expect("write gate lock").clone() {
        gate.pause(true);
    }

    Ok(json!({
        "path": prepared.path,
        "action": prepared.action.as_str(),
        "bytes_written": prepared.bytes_written,
        "lines_added": prepared.diff_summary.lines_added,
        "lines_removed": prepared.diff_summary.lines_removed,
    }))
}

#[cfg(not(unix))]
#[allow(clippy::too_many_arguments)]
pub(super) fn precheck_write(
    _workspace: &Workspace,
    _p: &WriteParams,
    _limits: &WorkspaceToolLimits,
    _write_limits: &WriteToolLimits,
    _observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    _seen_write_targets: &HashSet<WriteTargetKey>,
    _protected_storage: Option<&super::execute::ProtectedStorage>,
    _control: &OperationControl,
) -> Result<PreparedWrite, OperationError> {
    Err(WorkspaceError::UnsupportedPlatform.into())
}

#[cfg(not(unix))]
#[allow(clippy::too_many_arguments)]
pub(super) fn precheck_edit(
    _workspace: &Workspace,
    _p: &EditParams,
    _limits: &WorkspaceToolLimits,
    _write_limits: &WriteToolLimits,
    _observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    _seen_write_targets: &HashSet<WriteTargetKey>,
    _protected_storage: Option<&super::execute::ProtectedStorage>,
    _control: &OperationControl,
) -> Result<PreparedWrite, OperationError> {
    Err(WorkspaceError::UnsupportedPlatform.into())
}

#[cfg(not(unix))]
pub(super) fn execute_prepared_write(
    _workspace: &Workspace,
    _prepared: &PreparedWrite,
    _write_limits: &WriteToolLimits,
    _observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    _staged_checkpoints: Option<&Mutex<Vec<StagedCheckpointFile>>>,
    _control: &OperationControl,
    #[cfg(test)] _write_gate: &Mutex<Option<Arc<TestGate>>>,
) -> Result<Value, OperationError> {
    Err(WorkspaceError::UnsupportedPlatform.into())
}

#[cfg(unix)]
fn write_operation(
    workspace: &Workspace,
    p: &WriteParams,
    limits: &WorkspaceToolLimits,
    write_limits: &WriteToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    control: &OperationControl,
    #[cfg(test)] write_gate: &Mutex<Option<Arc<TestGate>>>,
) -> Result<Value, OperationError> {
    let seen = HashSet::new();
    let prepared = precheck_write(
        workspace,
        p,
        limits,
        write_limits,
        observations,
        &seen,
        None,
        control,
    )?;
    execute_prepared_write(
        workspace,
        &prepared,
        write_limits,
        observations,
        None,
        control,
        #[cfg(test)]
        write_gate,
    )
}

#[cfg(unix)]
fn edit_operation(
    workspace: &Workspace,
    p: &EditParams,
    limits: &WorkspaceToolLimits,
    write_limits: &WriteToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    control: &OperationControl,
    #[cfg(test)] write_gate: &Mutex<Option<Arc<TestGate>>>,
) -> Result<Value, OperationError> {
    let seen = HashSet::new();
    let prepared = precheck_edit(
        workspace,
        p,
        limits,
        write_limits,
        observations,
        &seen,
        None,
        control,
    )?;
    execute_prepared_write(
        workspace,
        &prepared,
        write_limits,
        observations,
        None,
        control,
        #[cfg(test)]
        write_gate,
    )
}
