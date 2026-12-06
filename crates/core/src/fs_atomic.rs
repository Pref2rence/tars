//! Shared path-based atomic file replacement and parent-directory durability helpers.

pub(crate) use tars_config::fs_atomic::{ReplaceMode, atomic_write_bytes, sync_parent_dir};
