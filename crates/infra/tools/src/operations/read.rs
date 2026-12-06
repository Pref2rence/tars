//! Read-only directory listing and bounded file/image inspection operations.

#![cfg_attr(not(unix), allow(dead_code, unused_imports, unused_variables))]

use crate::control::{OperationControl, OperationError, fits, json_escaped_len};
use crate::parameters::{ListParams, ReadParams};
#[cfg(unix)]
use crate::workspace::map_errno;
use crate::workspace::{FileIdentity, FileVersion, Workspace, WorkspaceError};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Mutex, atomic::Ordering};
use tars_context::media::{
    MAX_IMAGE_BYTES, MediaError, MediaVault, detect_image_mime, prepare_image_from_bytes,
};
use tars_kernel::definition::WorkspaceToolLimits;

#[cfg(unix)]
pub(super) fn list(
    workspace: &Workspace,
    p: &ListParams,
    limits: &WorkspaceToolLimits,
    control: &OperationControl,
) -> Result<Value, OperationError> {
    use rustix::fs::{Dir, FileType};
    let fd = workspace.directory(&p.path)?;
    let mut dir = Dir::new(fd).map_err(map_errno)?;
    let limit = p.limit.unwrap_or(limits.max_directory_entries);
    let mut output = json!({"path":p.path,"entries":[],"truncated":false,"limit_reason":null});
    let mut count = 0;
    while let Some(entry) = dir.read() {
        control.check()?;
        let entry = entry.map_err(map_errno)?;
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

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn read_image_response(
    mut file: std::fs::File,
    stat: &rustix::fs::Stat,
    mut bytes: Vec<u8>,
    eof: bool,
    p: &ReadParams,
    detected_mime: &'static str,
    media_vault: Option<&MediaVault>,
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
    if declared_size > MAX_IMAGE_BYTES as u64 {
        return Err(OperationError::Failed(
            MediaError::FileTooLarge {
                size_bytes: declared_size,
                max_bytes: MAX_IMAGE_BYTES,
            }
            .to_string(),
        ));
    }
    if !eof {
        let cap = MAX_IMAGE_BYTES + 1;
        read_bounded_chunks(&mut file, &mut bytes, cap, control, scanned)?;
    }
    let prepared = prepare_image_from_bytes(bytes, Some(&p.path))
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
pub(super) fn read_with_default_lines(
    workspace: &Workspace,
    p: &ReadParams,
    limits: &WorkspaceToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    default_max_lines: usize,
    media_vault: Option<&MediaVault>,
    allow_media: bool,
    control: &OperationControl,
) -> Result<(Value, Vec<causa::kernel::MediaRef>), OperationError> {
    let mut file = workspace.file(&p.path)?;
    let stat = rustix::fs::fstat(&file).map_err(map_errno)?;
    let mut scanned = 0;
    let probe_limit = limits.max_file_scan_bytes.min(12);
    let mut probe = Vec::with_capacity(probe_limit);
    let probe_eof = if probe_limit > 0 {
        read_bounded_chunks(&mut file, &mut probe, probe_limit, control, &mut scanned)?
    } else {
        false
    };
    if let Some(detected_mime) = detect_image_mime(&probe) {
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
