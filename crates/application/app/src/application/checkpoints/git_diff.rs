use super::super::saving;
use super::super::types::{
    ApplicationError, WorkspaceDiffFile, WorkspaceDiffReport, WorkspaceDiffSource,
    WorkspaceDiffStatus,
};
use super::capture::{CollapsedFilePlan, sha256_hex};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tars_tools::compute_diff;
use tars_tools::workspace::Workspace;
#[cfg(not(any(unix, windows)))]
use tars_tools::workspace::{FileVersion, WorkspaceError};
use tokio::io::AsyncReadExt;

const GIT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_DIFF_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_GIT_DIFF_BYTES: usize = 512 * 1024;
const MAX_GIT_LIST_BYTES: usize = 256 * 1024;
const MAX_DIFF_FILES: usize = 100;
const MAX_FILE_DIFF_BYTES: usize = 64 * 1024;
pub(super) const MAX_UNTRACKED_FILE_BYTES: usize = 256 * 1024;

pub(super) fn synthesize_checkpoint_diff(
    workspace_root: &Path,
    collapsed: &BTreeMap<String, CollapsedFilePlan>,
    max_read_bytes: usize,
) -> Result<WorkspaceDiffReport, ApplicationError> {
    #[cfg(any(unix, windows))]
    let ws = Workspace::open(workspace_root)?;
    let mut files = Vec::new();
    let mut truncated = false;
    let mut total_diff_bytes = 0usize;

    for (rel_path, plan) in collapsed {
        if files.len() >= MAX_DIFF_FILES {
            truncated = true;
            break;
        }
        #[cfg(any(unix, windows))]
        let current_bytes = ws
            .read_file_bytes_and_mode(rel_path, max_read_bytes)?
            .map(|(bytes, _, _)| bytes);
        #[cfg(not(any(unix, windows)))]
        let current_bytes = read_non_unix_bounded(workspace_root, rel_path, max_read_bytes)?;

        let (status, summary) = match (plan.existed, current_bytes) {
            (false, None) => continue,
            (false, Some(cur)) => (
                WorkspaceDiffStatus::Added,
                render_bytes_diff(rel_path, &[], &cur),
            ),
            (true, None) => {
                let pre = plan.pre_bytes.as_deref().unwrap_or(&[]);
                (
                    WorkspaceDiffStatus::Deleted,
                    render_bytes_diff(rel_path, pre, &[]),
                )
            }
            (true, Some(cur)) => {
                let cur_sha = sha256_hex(&cur);
                if plan.pre_sha256.as_deref() == Some(cur_sha.as_str()) {
                    continue;
                }
                let pre = plan.pre_bytes.as_deref().unwrap_or(&[]);
                (
                    WorkspaceDiffStatus::Modified,
                    render_bytes_diff(rel_path, pre, &cur),
                )
            }
        };

        let (diff, file_trunc) = bound_diff_text(summary.diff, MAX_FILE_DIFF_BYTES);
        if file_trunc {
            truncated = true;
        }
        total_diff_bytes = total_diff_bytes.saturating_add(diff.len());
        files.push(WorkspaceDiffFile {
            path: rel_path.clone(),
            status,
            lines_added: summary.lines_added,
            lines_removed: summary.lines_removed,
            diff,
        });
        if total_diff_bytes >= MAX_GIT_DIFF_BYTES {
            truncated = true;
            break;
        }
    }

    Ok(WorkspaceDiffReport {
        source: WorkspaceDiffSource::Checkpoints,
        files,
        truncated,
        notice: Some(
            "Not a Git repository; showing changes tracked by TARS write_file/edit_file checkpoints (run_command side effects are not included)."
                .to_owned(),
        ),
    })
}

#[cfg(not(any(unix, windows)))]
fn read_non_unix_bounded(
    workspace_root: &Path,
    rel_path: &str,
    max_read_bytes: usize,
) -> Result<Option<Vec<u8>>, ApplicationError> {
    use std::io::Read;
    let components = Workspace::components(rel_path)?;
    let mut path = workspace_root.to_path_buf();
    for component in components {
        path.push(component);
    }
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(WorkspaceError::Io(err).into()),
    };
    let mut bytes = Vec::new();
    file.take(max_read_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(WorkspaceError::Io)?;
    if bytes.len() > max_read_bytes {
        bytes.truncate(max_read_bytes);
    }
    Ok(Some(bytes))
}

fn render_bytes_diff(rel_path: &str, old: &[u8], new: &[u8]) -> tars_tools::DiffSummary {
    let old_text = (!old.contains(&0))
        .then(|| std::str::from_utf8(old).ok())
        .flatten();
    let new_text = (!new.contains(&0))
        .then(|| std::str::from_utf8(new).ok())
        .flatten();
    match (old_text, new_text) {
        (Some(old_str), Some(new_str)) => compute_diff(rel_path, old_str, new_str),
        _ => tars_tools::DiffSummary {
            diff: format!(
                "Binary files a/{rel_path} ({} bytes) and b/{rel_path} ({} bytes) differ\n",
                old.len(),
                new.len()
            ),
            lines_added: 0,
            lines_removed: 0,
        },
    }
}

fn bound_diff_text(mut diff: String, limit: usize) -> (String, bool) {
    if diff.len() <= limit {
        return (diff, false);
    }
    let mut end = limit;
    while end > 0 && !diff.is_char_boundary(end) {
        end -= 1;
    }
    diff.truncate(end);
    diff.push_str("\n... [diff truncated]\n");
    (diff, true)
}

async fn run_bounded_git(
    root: &Path,
    args: &[&str],
    max_bytes: usize,
    timeout: Duration,
) -> Option<(bool, Vec<u8>, bool)> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;

    let work = async {
        let mut buf = Vec::with_capacity(max_bytes.min(16 * 1024));
        let mut chunk = [0_u8; 8192];
        let mut truncated = false;
        loop {
            let n = stdout.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            let remaining = max_bytes.saturating_sub(buf.len());
            if remaining == 0 {
                truncated = true;
                break;
            }
            let take = n.min(remaining);
            buf.extend_from_slice(&chunk[..take]);
            if take < n {
                truncated = true;
                break;
            }
        }
        if truncated {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Some((true, buf, true));
        }
        let status = child.wait().await.ok()?;
        Some((status.success(), buf, false))
    };

    tokio::time::timeout(timeout, work).await.ok().flatten()
}

pub(super) async fn git_worktree_diff(
    root: &Path,
    io: &Arc<tokio::sync::Semaphore>,
) -> Result<Option<WorkspaceDiffReport>, ApplicationError> {
    let Some((ok, probe_out, _)) = run_bounded_git(
        root,
        &["rev-parse", "--is-inside-work-tree"],
        256,
        GIT_PROBE_TIMEOUT,
    )
    .await
    else {
        return Ok(None);
    };
    if !ok || String::from_utf8_lossy(&probe_out).trim() != "true" {
        return Ok(None);
    }

    let has_head = run_bounded_git(
        root,
        &["rev-parse", "--verify", "HEAD"],
        256,
        GIT_PROBE_TIMEOUT,
    )
    .await
    .is_some_and(|(success, _, _)| success);

    let diff_args: &[&str] = if has_head {
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            "HEAD",
            "--",
        ]
    } else {
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            "--cached",
            "--",
        ]
    };

    let (diff_ok, diff_bytes, mut truncated) =
        run_bounded_git(root, diff_args, MAX_GIT_DIFF_BYTES, GIT_DIFF_TIMEOUT)
            .await
            .unwrap_or((false, Vec::new(), false));

    let mut files = if diff_ok || truncated {
        let (parsed, parse_trunc) = parse_git_unified_diff(&diff_bytes);
        if parse_trunc {
            truncated = true;
        }
        parsed
    } else {
        Vec::new()
    };

    let mut seen_paths: HashSet<String> = files.iter().map(|f| f.path.clone()).collect();

    if files.len() < MAX_DIFF_FILES
        && let Some((ls_ok, ls_bytes, ls_trunc)) = run_bounded_git(
            root,
            &[
                "-c",
                "core.quotePath=false",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
            ],
            MAX_GIT_LIST_BYTES,
            GIT_PROBE_TIMEOUT,
        )
        .await
        && ls_ok
    {
        if ls_trunc {
            truncated = true;
        }
        let mut untracked_paths = Vec::new();
        for raw in ls_bytes.split(|&b| b == 0) {
            if raw.is_empty() {
                continue;
            }
            if let Ok(path) = std::str::from_utf8(raw)
                && !seen_paths.contains(path)
            {
                seen_paths.insert(path.to_owned());
                untracked_paths.push(path.to_owned());
                if files.len() + untracked_paths.len() >= MAX_DIFF_FILES {
                    truncated = true;
                    break;
                }
            }
        }
        if !untracked_paths.is_empty() {
            let root_owned = root.to_path_buf();
            let untracked_files = saving::io_semaphore(io, move || {
                build_untracked_diff_files(&root_owned, untracked_paths)
            })
            .await?;
            for (file, file_trunc) in untracked_files {
                if file_trunc {
                    truncated = true;
                }
                files.push(file);
            }
        }
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    if files.len() > MAX_DIFF_FILES {
        files.truncate(MAX_DIFF_FILES);
        truncated = true;
    }

    Ok(Some(WorkspaceDiffReport {
        source: WorkspaceDiffSource::Git,
        files,
        truncated,
        notice: None,
    }))
}

fn build_untracked_diff_files(
    root: &Path,
    paths: Vec<String>,
) -> Result<Vec<(WorkspaceDiffFile, bool)>, ApplicationError> {
    #[cfg(any(unix, windows))]
    let ws = Workspace::open(root)?;
    let mut out = Vec::with_capacity(paths.len());
    for rel_path in paths {
        #[cfg(any(unix, windows))]
        let read_res = ws.read_file_bytes_and_mode(&rel_path, MAX_UNTRACKED_FILE_BYTES);
        #[cfg(not(any(unix, windows)))]
        let read_res =
            read_non_unix_bounded(root, &rel_path, MAX_UNTRACKED_FILE_BYTES).map(|opt| {
                opt.map(|bytes| {
                    (
                        bytes,
                        0o644,
                        FileVersion {
                            dev: 0,
                            ino: 0,
                            size: 0,
                            mtime_secs: 0,
                            mtime_nanos: 0,
                            hash: 0,
                        },
                    )
                })
            });

        match read_res {
            Ok(Some((bytes, _, _))) => {
                let summary = render_bytes_diff(&rel_path, &[], &bytes);
                let (diff, file_trunc) = bound_diff_text(summary.diff, MAX_FILE_DIFF_BYTES);
                out.push((
                    WorkspaceDiffFile {
                        path: rel_path,
                        status: WorkspaceDiffStatus::Added,
                        lines_added: summary.lines_added,
                        lines_removed: summary.lines_removed,
                        diff,
                    },
                    file_trunc,
                ));
            }
            Ok(None) => {}
            Err(_) => {
                out.push((
                    WorkspaceDiffFile {
                        path: rel_path,
                        status: WorkspaceDiffStatus::Added,
                        lines_added: 0,
                        lines_removed: 0,
                        diff: "(untracked file exceeds preview bound or is unreadable)\n"
                            .to_owned(),
                    },
                    true,
                ));
            }
        }
    }
    Ok(out)
}

fn parse_git_unified_diff(bytes: &[u8]) -> (Vec<WorkspaceDiffFile>, bool) {
    let text = String::from_utf8_lossy(bytes);
    let mut chunks: Vec<&str> = Vec::new();
    let mut start: Option<usize> = None;
    let mut offset = 0usize;

    for line in text.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            if let Some(prev) = start {
                chunks.push(&text[prev..offset]);
            }
            start = Some(offset);
        }
        offset += line.len();
    }
    if let Some(prev) = start {
        chunks.push(&text[prev..]);
    }

    let mut files = Vec::new();
    let mut truncated = false;
    for chunk in chunks {
        if files.len() >= MAX_DIFF_FILES {
            truncated = true;
            break;
        }
        if let Some((file, file_trunc)) = parse_git_diff_chunk(chunk) {
            if file_trunc {
                truncated = true;
            }
            files.push(file);
        }
    }
    (files, truncated)
}

fn parse_git_diff_chunk(chunk: &str) -> Option<(WorkspaceDiffFile, bool)> {
    let mut status = WorkspaceDiffStatus::Modified;
    let mut path_from_header: Option<String> = None;
    let mut path_old: Option<String> = None;
    let mut path_new: Option<String> = None;
    let mut rename_to: Option<String> = None;
    let mut in_hunk = false;
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;

    for line in chunk.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some((_, b_part)) = rest.split_once(" b/") {
                path_from_header = Some(b_part.to_owned());
            }
            continue;
        }
        if line.starts_with("@@ ") {
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            if line.starts_with("new file mode ") {
                status = WorkspaceDiffStatus::Added;
            } else if line.starts_with("deleted file mode ") {
                status = WorkspaceDiffStatus::Deleted;
            } else if line.starts_with("rename from ") {
                status = WorkspaceDiffStatus::Renamed;
            } else if let Some(target) = line.strip_prefix("rename to ") {
                status = WorkspaceDiffStatus::Renamed;
                rename_to = Some(target.to_owned());
            } else if let Some(old) = line.strip_prefix("--- a/") {
                path_old = Some(old.to_owned());
            } else if let Some(new) = line.strip_prefix("+++ b/") {
                path_new = Some(new.to_owned());
            }
            continue;
        }
        if line.starts_with('+') && !line.starts_with("+++ ") {
            lines_added += 1;
        } else if line.starts_with('-') && !line.starts_with("--- ") {
            lines_removed += 1;
        }
    }

    let path = rename_to.or(path_new).or(path_old).or(path_from_header)?;
    let (diff, file_trunc) = bound_diff_text(chunk.to_owned(), MAX_FILE_DIFF_BYTES);
    Some((
        WorkspaceDiffFile {
            path,
            status,
            lines_added,
            lines_removed,
            diff,
        },
        file_trunc,
    ))
}
