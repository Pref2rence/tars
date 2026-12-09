//! Pinned workspace roots and safe relative filesystem access (re-exported from `tars-tools`).

#[cfg_attr(not(any(unix, windows)), allow(unused_imports))]
pub(crate) use tars_tools::workspace::AtomicWriteError;
#[cfg(all(test, unix))]
pub(crate) use tars_tools::workspace::EntryKind;
pub use tars_tools::workspace::{
    FileIdentity, FileVersion, Workspace, WorkspaceError, WorkspacePathCandidate,
    complete_workspace_paths, search_workspace_paths,
};
