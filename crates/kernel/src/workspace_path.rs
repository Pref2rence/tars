//! Pure lexical workspace path validation and file identity primitives.

use std::path::{Component, Path};

/// Filesystem identity of a regular file (device identifier and inode number).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    /// Device identifier of the filesystem containing the file.
    pub dev: u64,
    /// Inode number of the file.
    pub ino: u64,
}

/// Error returned when a workspace-relative path fails pure lexical validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid workspace-relative path")]
pub struct InvalidWorkspacePath;

/// Version-control metadata directory names that built-in tools never write or search.
pub const VCS_METADATA: [&str; 4] = [".git", ".hg", ".svn", ".jj"];

/// Whether a single path component names version-control metadata (ASCII case-insensitive).
pub fn is_vcs_metadata_name(name: &str) -> bool {
    VCS_METADATA
        .iter()
        .any(|metadata| name.eq_ignore_ascii_case(metadata))
}

/// Returns the first path component naming version-control metadata, if any.
pub fn vcs_metadata_component(components: &[String]) -> Option<&str> {
    components
        .iter()
        .find(|name| is_vcs_metadata_name(name))
        .map(String::as_str)
}

/// Parse and validate a workspace-relative path purely lexically into normal path components.
///
/// Rejects empty paths, lengths above 4096 bytes, NUL bytes, backslashes, root prefixes,
/// and `..` parent traversal segments.
pub fn parse_workspace_components(path: &str) -> Result<Vec<String>, InvalidWorkspacePath> {
    if path.is_empty() || path.len() > 4096 || path.contains('\0') || path.contains('\\') {
        return Err(InvalidWorkspacePath);
    }
    let mut parts = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) => {
                parts.push(name.to_str().ok_or(InvalidWorkspacePath)?.to_owned())
            }
            _ => return Err(InvalidWorkspacePath),
        }
    }
    Ok(parts)
}
