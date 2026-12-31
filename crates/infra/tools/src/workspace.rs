//! Pinned workspace roots and safe relative filesystem access.
//!
//! On Unix, each path component is opened relative to an already opened directory,
//! without following symbolic links. On Windows, each path component is opened with
//! `FILE_FLAG_OPEN_REPARSE_POINT`, pinned against concurrent directory renames, and
//! checked against the workspace volume serial number. This is neither an atomic
//! filesystem snapshot nor an OS sandbox.

mod access;
#[cfg(windows)]
mod windows_fs;
mod write;

#[cfg(any(unix, windows))]
pub use access::{EntryKind, FileStat};
pub use access::{
    Workspace, WorkspaceError, WorkspacePathCandidate, complete_workspace_paths,
    search_workspace_paths,
};
#[cfg(unix)]
pub use access::{WorkspaceDir, WorkspaceDirEntry, WorkspaceDirIter, map_errno};
#[cfg(windows)]
pub use windows_fs::{WorkspaceDir, WorkspaceDirEntry, WorkspaceDirIter};
#[cfg_attr(not(any(unix, windows)), allow(unused_imports))]
pub use write::AtomicWriteError;
#[cfg(unix)]
pub use write::file_identity_from_stat;
pub use write::{FileIdentity, FileVersion};

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
#[cfg(all(test, target_os = "windows"))]
mod windows_tests;
