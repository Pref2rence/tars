//! Instruction file reading (`AGENTS.md` / `CLAUDE.md`), path canonicalization,
//! and post-tool subdirectory instruction discovery (`SubdirInstructionsProcessor`).

use super::contract::DynamicSection;
use super::sections::sanitize_instruction_text;
use super::types::{
    MAX_DISCOVERED_INSTRUCTION_DIRS, PreludeDiagnostic, PreludeDiagnosticKind, PreludeError,
};
use async_trait::async_trait;
use causa::kernel::{
    ProcessorContext, ProcessorError, ToolBatch, ToolBatchProcessor, ToolResultStatus,
};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use tars_kernel::policy::escape_untrusted_text;

pub(super) const MAX_PRELUDE_FILE_BYTES: usize = 1024 * 1024;

pub(super) fn validate_relative_instruction_dir(rel_str: &str) -> Option<PathBuf> {
    if rel_str.is_empty()
        || rel_str.contains('\0')
        || rel_str.starts_with('/')
        || rel_str.ends_with('/')
        || rel_str.contains("//")
    {
        return None;
    }
    let rel_path = Path::new(rel_str);
    if rel_path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) if !part.is_empty() => normalized.push(part),
            _ => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

pub(super) fn subdir_instruction_exists_inside_root(canon_root: &Path, rel_dir: &Path) -> bool {
    let candidate_dir = canon_root.join(rel_dir);
    let Ok(canon_dir) = fs::canonicalize(&candidate_dir) else {
        return false;
    };
    if !canon_dir.starts_with(canon_root) || canon_dir == canon_root {
        return false;
    }
    let Ok(Some((_, candidate_file))) = select_dir_instruction_candidate(&canon_dir) else {
        return false;
    };
    let Ok(canon_file) = fs::canonicalize(&candidate_file) else {
        return false;
    };
    canon_file.starts_with(canon_root) && fs::metadata(&canon_file).is_ok_and(|meta| meta.is_file())
}

enum InstructionReadOutcome {
    Found(String),
    NotFound,
    Failed {
        path: PathBuf,
        failure: FileReadFailure,
    },
}

fn read_dir_instructions(dir: &Path, section: DynamicSection) -> InstructionReadOutcome {
    let primary_path = dir.join("AGENTS.md");
    match read_text_file(&primary_path) {
        Ok(text) => {
            if text.trim().is_empty() {
                InstructionReadOutcome::NotFound
            } else {
                InstructionReadOutcome::Found(sanitize_instruction_text(&text, section.xml_tag()))
            }
        }
        Err(FileReadFailure::NotFound) => {
            if section != DynamicSection::WorkspaceInstructions {
                return InstructionReadOutcome::NotFound;
            }
            let fallback_path = dir.join("CLAUDE.md");
            match read_text_file(&fallback_path) {
                Ok(text) => {
                    if text.trim().is_empty() {
                        InstructionReadOutcome::NotFound
                    } else {
                        InstructionReadOutcome::Found(sanitize_instruction_text(
                            &text,
                            section.xml_tag(),
                        ))
                    }
                }
                Err(FileReadFailure::NotFound) => InstructionReadOutcome::NotFound,
                Err(failure) => InstructionReadOutcome::Failed {
                    path: fallback_path,
                    failure,
                },
            }
        }
        Err(failure) => InstructionReadOutcome::Failed {
            path: primary_path,
            failure,
        },
    }
}

pub(super) fn read_optional_agents_md_strict(
    dir: Option<&Path>,
    section: DynamicSection,
) -> Result<Option<String>, PreludeError> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    match read_dir_instructions(dir, section) {
        InstructionReadOutcome::Found(sanitized_text) => Ok(Some(sanitized_text)),
        InstructionReadOutcome::NotFound => Ok(None),
        InstructionReadOutcome::Failed { path, failure } => Err(failure.into_error(path)),
    }
}

pub(super) fn read_explicit_dynamic_file_strict(
    path: &Path,
) -> Result<Option<String>, PreludeError> {
    match read_text_file(path) {
        Ok(text) => {
            if text.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(sanitize_instruction_text(
                    &text,
                    DynamicSection::DynamicCustom.xml_tag(),
                )))
            }
        }
        Err(err) => Err(err.into_error(path.to_owned())),
    }
}
enum FileReadFailure {
    NotFound,
    Io(io::ErrorKind),
    NotAFile,
    TooLarge,
    InvalidUtf8,
}

impl FileReadFailure {
    fn into_error(self, path: std::path::PathBuf) -> PreludeError {
        match self {
            Self::NotFound => PreludeError::Io {
                path,
                kind: io::ErrorKind::NotFound,
            },
            Self::Io(kind) => PreludeError::Io { path, kind },
            Self::NotAFile => PreludeError::NotAFile { path },
            Self::TooLarge => PreludeError::TooLarge {
                path,
                limit: MAX_PRELUDE_FILE_BYTES,
            },
            Self::InvalidUtf8 => PreludeError::InvalidUtf8 { path },
        }
    }

    fn into_diagnostic(
        self,
        section: DynamicSection,
        path: std::path::PathBuf,
    ) -> PreludeDiagnostic {
        match self {
            Self::NotFound => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::IoError,
                message: "file not found".into(),
            },
            Self::Io(kind) => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::IoError,
                message: format!("I/O error reading prelude file: {kind:?}"),
            },
            Self::NotAFile => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::NotAFile,
                message: "prelude path is not a regular file".into(),
            },
            Self::TooLarge => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::TooLarge,
                message: format!("prelude file exceeds {MAX_PRELUDE_FILE_BYTES} bytes"),
            },
            Self::InvalidUtf8 => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::InvalidUtf8,
                message: "prelude file is not valid UTF-8".into(),
            },
        }
    }
}

fn read_text_file(path: &Path) -> Result<String, FileReadFailure> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(FileReadFailure::NotFound);
        }
        Err(error) => return Err(FileReadFailure::Io(error.kind())),
    };
    if !meta.is_file() {
        return Err(FileReadFailure::NotAFile);
    }
    let file = File::open(path).map_err(|e| FileReadFailure::Io(e.kind()))?;
    let mut bytes = Vec::new();
    file.take(MAX_PRELUDE_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| FileReadFailure::Io(e.kind()))?;
    if bytes.len() > MAX_PRELUDE_FILE_BYTES {
        return Err(FileReadFailure::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| FileReadFailure::InvalidUtf8)
}

pub(super) fn read_optional_agents_md_tolerant(
    dir: Option<&Path>,
    section: DynamicSection,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Result<Option<String>, ()> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    match read_dir_instructions(dir, section) {
        InstructionReadOutcome::Found(sanitized_text) => Ok(Some(sanitized_text)),
        InstructionReadOutcome::NotFound => Ok(None),
        InstructionReadOutcome::Failed { path, failure } => {
            diagnostics.push(failure.into_diagnostic(section, path));
            Err(())
        }
    }
}

pub(super) fn merge_subdir_workspace_instructions(
    workspace_root: Option<&Path>,
    root_opt: Option<String>,
    discovered_dirs: &BTreeSet<PathBuf>,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Option<String> {
    if discovered_dirs.is_empty() {
        return root_opt;
    }
    let Some(root) = workspace_root else {
        return root_opt;
    };
    let Ok(canon_root) = fs::canonicalize(root) else {
        return root_opt;
    };

    let mut segments = Vec::new();
    if let Some(root_text) = root_opt {
        segments.push(root_text);
    }
    for rel_dir in discovered_dirs.iter().take(MAX_DISCOVERED_INSTRUCTION_DIRS) {
        if rel_dir.as_os_str().is_empty() {
            continue;
        }
        if let Some((file_name, sanitized_text)) =
            read_subdir_instructions_tolerant(&canon_root, rel_dir, diagnostics)
        {
            let rel_display = escape_untrusted_text(&rel_dir.to_string_lossy()).replace('\\', "/");
            let header = sanitize_instruction_text(
                &format!("<!-- {rel_display}/{file_name} -->"),
                DynamicSection::WorkspaceInstructions.xml_tag(),
            );
            segments.push(format!("{header}\n{sanitized_text}"));
        }
    }
    if segments.is_empty() {
        None
    } else {
        Some(segments.join("\n\n"))
    }
}

fn read_subdir_instructions_tolerant(
    canon_root: &Path,
    rel_dir: &Path,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Option<(&'static str, String)> {
    let candidate_dir = canon_root.join(rel_dir);
    let canon_dir = match fs::canonicalize(&candidate_dir) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            diagnostics.push(
                FileReadFailure::Io(error.kind())
                    .into_diagnostic(DynamicSection::WorkspaceInstructions, candidate_dir),
            );
            return None;
        }
    };
    if !canon_dir.starts_with(canon_root) || canon_dir == canon_root {
        diagnostics.push(PreludeDiagnostic {
            section: Some(DynamicSection::WorkspaceInstructions),
            path: candidate_dir,
            kind: PreludeDiagnosticKind::IoError,
            message: "subdirectory instruction path resolves outside workspace root".into(),
        });
        return None;
    }

    let (file_name, candidate_file) = match select_dir_instruction_candidate(&canon_dir) {
        Ok(Some(chosen)) => chosen,
        Ok(None) => return None,
        Err((path, failure)) => {
            diagnostics.push(failure.into_diagnostic(DynamicSection::WorkspaceInstructions, path));
            return None;
        }
    };
    let canon_file = match fs::canonicalize(&candidate_file) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            diagnostics.push(
                FileReadFailure::Io(error.kind())
                    .into_diagnostic(DynamicSection::WorkspaceInstructions, candidate_file),
            );
            return None;
        }
    };
    if !canon_file.starts_with(canon_root) {
        diagnostics.push(PreludeDiagnostic {
            section: Some(DynamicSection::WorkspaceInstructions),
            path: candidate_file,
            kind: PreludeDiagnosticKind::IoError,
            message: "subdirectory instruction file resolves outside workspace root".into(),
        });
        return None;
    }

    match read_text_file(&canon_file) {
        Ok(text) => {
            if text.trim().is_empty() {
                None
            } else {
                Some((
                    file_name,
                    sanitize_instruction_text(
                        &text,
                        DynamicSection::WorkspaceInstructions.xml_tag(),
                    ),
                ))
            }
        }
        Err(FileReadFailure::NotFound) => None,
        Err(failure) => {
            diagnostics.push(
                failure.into_diagnostic(DynamicSection::WorkspaceInstructions, candidate_file),
            );
            None
        }
    }
}

/// Safely read a subdirectory's `AGENTS.md` (or fallback `CLAUDE.md`) strictly
/// inside `workspace_root`, reusing the prelude's canonicalization, symlink
/// escape rejection, and bounded UTF-8 file read.
///
/// Returns `Some((file_name, raw_text))` when a non-empty regular UTF-8 file
/// exists inside `workspace_root`, or `None` when absent, unreadable, invalid
/// UTF-8, oversized, or escaping `workspace_root`.
/// Safely read a subdirectory's `AGENTS.md` or fallback `CLAUDE.md` raw UTF-8 content.
pub fn read_subdir_instruction_file_raw(
    workspace_root: &Path,
    rel_dir: &Path,
) -> Option<(&'static str, String)> {
    if rel_dir.as_os_str().is_empty() {
        return None;
    }
    let canon_root = fs::canonicalize(workspace_root).ok()?;
    let candidate_dir = canon_root.join(rel_dir);
    let canon_dir = fs::canonicalize(&candidate_dir).ok()?;
    if !canon_dir.starts_with(&canon_root) || canon_dir == canon_root {
        return None;
    }
    let (file_name, candidate_file) = select_dir_instruction_candidate(&canon_dir).ok()??;
    let canon_file = fs::canonicalize(&candidate_file).ok()?;
    if !canon_file.starts_with(&canon_root) {
        return None;
    }
    let text = read_text_file(&canon_file).ok()?;
    if text.trim().is_empty() {
        None
    } else {
        Some((file_name, text))
    }
}

fn select_dir_instruction_candidate(
    canon_dir: &Path,
) -> Result<Option<(&'static str, PathBuf)>, (PathBuf, FileReadFailure)> {
    let primary = canon_dir.join("AGENTS.md");
    match fs::symlink_metadata(&primary) {
        Ok(_) => Ok(Some(("AGENTS.md", primary))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let fallback = canon_dir.join("CLAUDE.md");
            match fs::symlink_metadata(&fallback) {
                Ok(_) => Ok(Some(("CLAUDE.md", fallback))),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err((fallback, FileReadFailure::Io(err.kind()))),
            }
        }
        Err(error) => Err((primary, FileReadFailure::Io(error.kind()))),
    }
}

pub(super) fn read_explicit_dynamic_file_tolerant(
    path: &Path,
    section: DynamicSection,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Result<Option<String>, ()> {
    match read_text_file(path) {
        Ok(text) => {
            if text.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(sanitize_instruction_text(&text, section.xml_tag())))
            }
        }
        // Runtime deletion of dynamic_context_file produces a removal block (`None`).
        Err(FileReadFailure::NotFound) => Ok(None),
        Err(err) => {
            diagnostics.push(err.into_diagnostic(section, path.to_owned()));
            Err(())
        }
    }
}

/// Post-execution processor discovering `AGENTS.md` / `CLAUDE.md` in ancestor
/// subdirectories touched by successful `read_file`, `write_file`, or `edit_file` calls.
pub struct SubdirInstructionsProcessor {
    canon_workspace_root: PathBuf,
    discovered_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl SubdirInstructionsProcessor {
    /// Construct a processor bound to `workspace_root` and the session's shared set.
    ///
    /// Returns `None` if `workspace_root` cannot be canonicalized.
    pub fn new(
        workspace_root: &Path,
        discovered_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    ) -> Option<Self> {
        let canon_workspace_root = fs::canonicalize(workspace_root).ok()?;
        Some(Self {
            canon_workspace_root,
            discovered_dirs,
        })
    }

    fn inspect_tool_path(&self, raw_path: &str) {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return;
        }
        let candidate_path = {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.canon_workspace_root.join(p)
            }
        };
        let Ok(canon_target) = fs::canonicalize(&candidate_path) else {
            return;
        };
        if !canon_target.starts_with(&self.canon_workspace_root) {
            return;
        }
        let Some(target_parent) = canon_target.parent() else {
            return;
        };
        if !target_parent.starts_with(&self.canon_workspace_root) {
            return;
        }
        let Ok(rel_parent) = target_parent.strip_prefix(&self.canon_workspace_root) else {
            return;
        };
        if rel_parent.as_os_str().is_empty() {
            return;
        }

        let mut acc = PathBuf::new();
        for comp in rel_parent.components() {
            let Component::Normal(part) = comp else {
                continue;
            };
            acc.push(part);
            let dir_path = self.canon_workspace_root.join(&acc);
            let Ok(canon_dir) = fs::canonicalize(&dir_path) else {
                continue;
            };
            if !canon_dir.starts_with(&self.canon_workspace_root)
                || canon_dir == self.canon_workspace_root
            {
                continue;
            }
            let Ok(Some((_, candidate_file))) = select_dir_instruction_candidate(&canon_dir) else {
                continue;
            };
            let Ok(canon_file) = fs::canonicalize(&candidate_file) else {
                continue;
            };
            if !canon_file.starts_with(&self.canon_workspace_root)
                || !fs::metadata(&canon_file).is_ok_and(|meta| meta.is_file())
            {
                continue;
            }
            let Ok(canon_rel_dir) = canon_dir.strip_prefix(&self.canon_workspace_root) else {
                continue;
            };
            if canon_rel_dir.as_os_str().is_empty() {
                continue;
            }
            let mut set = self
                .discovered_dirs
                .lock()
                .expect("discovered instruction dirs lock");
            if !set.contains(canon_rel_dir) && set.len() < MAX_DISCOVERED_INSTRUCTION_DIRS {
                set.insert(canon_rel_dir.to_path_buf());
            }
        }
    }
}

#[async_trait]
impl ToolBatchProcessor for SubdirInstructionsProcessor {
    async fn process(
        &self,
        batch: &mut ToolBatch,
        _ctx: &ProcessorContext<'_>,
    ) -> Result<(), ProcessorError> {
        for entry in batch.results() {
            let Some((_, payload)) = entry.result() else {
                continue;
            };
            if payload.status != ToolResultStatus::Succeeded {
                continue;
            }
            let tool_name = entry.call().input.tool_name.as_str();
            if !matches!(tool_name, "read_file" | "write_file" | "edit_file") {
                continue;
            }
            if let Some(raw_path) = entry
                .call()
                .input
                .arguments
                .get("path")
                .and_then(serde_json::Value::as_str)
            {
                self.inspect_tool_path(raw_path);
            }
        }
        Ok(())
    }
}
