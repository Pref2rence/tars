//! Readable GitHub-Flavored Markdown (GFM) conversation export and safe file creation.

use std::io;
use std::path::{Path, PathBuf};
use tars_config::fs_atomic::{ReplaceMode, atomic_write_bytes};

pub use tars_context::export::{
    MarkdownExportOptions, render_conversation_markdown, safe_backtick_fence,
};

/// Errors returned when saving exported Markdown to disk.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// Destination path already exists; export refuses to overwrite existing files.
    #[error("export file already exists: {}", .0.display())]
    AlreadyExists(PathBuf),
    /// Filesystem I/O failure while creating or writing the export file.
    #[error("failed to write export file {}: {source}", path.display())]
    Io {
        /// Target path for the export operation.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

/// Atomically write `markdown` to a brand-new file at `path`, refusing to overwrite.
///
/// Uses create-new atomic persistence so existing files (or symlinks) fail with
/// [`ExportError::AlreadyExists`] without modification.
pub fn save_markdown_new(path: &Path, markdown: &str) -> Result<(), ExportError> {
    atomic_write_bytes(
        path,
        Some(".tars-export-"),
        markdown.as_bytes(),
        ReplaceMode::CreateNew,
    )
    .map(|_| ())
    .map_err(|source| {
        if source.kind() == io::ErrorKind::AlreadyExists {
            ExportError::AlreadyExists(path.to_path_buf())
        } else {
            ExportError::Io {
                path: path.to_path_buf(),
                source,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_markdown_new_writes_atomically_and_refuses_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("conversation.md");

        save_markdown_new(&target, "# Session\n\nfirst\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# Session\n\nfirst\n"
        );

        let err = save_markdown_new(&target, "# Session\n\noverwrite\n").unwrap_err();
        assert!(
            matches!(err, ExportError::AlreadyExists(ref p) if p == &target),
            "expected AlreadyExists, got {err:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# Session\n\nfirst\n"
        );
    }
}
