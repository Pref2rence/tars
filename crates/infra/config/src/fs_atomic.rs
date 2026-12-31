//! Shared path-based atomic file replacement and parent-directory durability helpers.
//!
//! Callers that write non-workspace application files (materials, command rule
//! files, downloaded tool binaries) share this primitive. Workspace file writes
//! intentionally stay on pinned-fd relative I/O (`openat` / `statat` / `renameat`)
//! so they remain symlink-safe against concurrent workspace tree mutations.

use std::io::{self, Write};
use std::path::Path;

/// How an atomic write handles an already-present destination path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaceMode {
    /// Atomically replace an existing file (or create if absent).
    Overwrite,
    /// Fail with [`io::ErrorKind::AlreadyExists`] without modifying an existing file.
    CreateNew,
}

/// Write `bytes` to a sibling temporary file, flush and `sync_all`, persist to
/// `path` according to `replace`, and perform a best-effort parent-directory sync.
///
/// Returns the exact number of bytes written. When `temp_prefix` is `Some`,
/// the temporary file uses that prefix via [`tempfile::Builder`].
pub fn atomic_write_bytes(
    path: &Path,
    temp_prefix: Option<&str>,
    bytes: &[u8],
    replace: ReplaceMode,
) -> io::Result<u64> {
    atomic_write_bytes_with_mode(path, temp_prefix, bytes, replace, None)
}

/// Write `bytes` to a sibling temporary file, flush and `sync_all`, optionally
/// apply a Unix permission mode before persisting to `path`, and perform a
/// best-effort parent-directory sync.
///
/// On non-Unix platforms, `mode` is accepted unconditionally and ignored.
pub fn atomic_write_bytes_with_mode(
    path: &Path,
    temp_prefix: Option<&str>,
    bytes: &[u8],
    replace: ReplaceMode,
    mode: Option<u32>,
) -> io::Result<u64> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut pending = match temp_prefix {
        Some(prefix) => tempfile::Builder::new()
            .prefix(prefix)
            .tempfile_in(parent)?,
        None => tempfile::NamedTempFile::new_in(parent)?,
    };
    pending.write_all(bytes)?;
    pending.as_file().sync_all()?;
    #[cfg(unix)]
    if let Some(raw_mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        pending
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(raw_mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    match replace {
        ReplaceMode::Overwrite => {
            pending.persist(path).map_err(|error| error.error)?;
        }
        ReplaceMode::CreateNew => {
            pending
                .persist_noclobber(path)
                .map_err(|error| error.error)?;
        }
    }
    sync_parent_dir(parent);
    Ok(u64::try_from(bytes.len()).unwrap_or(u64::MAX))
}

/// Best-effort parent-directory synchronization after an atomic rename on Unix.
///
/// Directory fsync is unsupported or restricted on some filesystems and non-Unix
/// platforms, so failures are intentionally ignored after the durable rename.
#[cfg(unix)]
pub fn sync_parent_dir(dir: &Path) {
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

/// No-op on non-Unix platforms where directory handles cannot be `fsync`ed.
#[cfg(not(unix))]
pub fn sync_parent_dir(_dir: &Path) {}

/// Error returned by Windows no-follow handle checks.
#[cfg(windows)]
pub(crate) enum WindowsNoFollowError {
    ReparsePoint,
    NotExpectedType,
    TooLarge,
    Io(io::Error),
}

/// Open a Windows directory handle with `FILE_FLAG_OPEN_REPARSE_POINT`, rejecting
/// symlinks, NTFS junctions, and non-directories. Holds out `FILE_SHARE_DELETE`
/// so the opened directory cannot be renamed while the caller holds the handle.
#[cfg(windows)]
pub(crate) fn open_dir_windows_nofollow(
    path: &Path,
) -> Result<std::fs::File, WindowsNoFollowError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;

    let dir = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(WindowsNoFollowError::Io)?;
    let meta = dir.metadata().map_err(WindowsNoFollowError::Io)?;
    let attrs = meta.file_attributes();
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(WindowsNoFollowError::ReparsePoint);
    }
    if (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        return Err(WindowsNoFollowError::NotExpectedType);
    }
    Ok(dir)
}

/// Open a Windows regular file handle with `FILE_FLAG_OPEN_REPARSE_POINT`,
/// rejecting symlinks/reparse points, non-regular files, and files larger than
/// `max_bytes`.
#[cfg(windows)]
pub(crate) fn open_regular_windows_nofollow(
    path: &Path,
    max_bytes: usize,
) -> Result<std::fs::File, WindowsNoFollowError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(WindowsNoFollowError::Io)?;
    let meta = file.metadata().map_err(WindowsNoFollowError::Io)?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(WindowsNoFollowError::ReparsePoint);
    }
    if !meta.file_type().is_file() {
        return Err(WindowsNoFollowError::NotExpectedType);
    }
    if meta.len() > max_bytes as u64 {
        return Err(WindowsNoFollowError::TooLarge);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn overwrite_replaces_existing_content_without_leftover_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("data.json");

        let written_first =
            atomic_write_bytes(&target, None, b"initial payload", ReplaceMode::Overwrite).unwrap();
        assert_eq!(written_first, 15);
        assert_eq!(std::fs::read(&target).unwrap(), b"initial payload");

        let written_second = atomic_write_bytes(
            &target,
            Some(".data.pending-"),
            b"updated",
            ReplaceMode::Overwrite,
        )
        .unwrap();
        assert_eq!(written_second, 7);
        assert_eq!(std::fs::read(&target).unwrap(), b"updated");
        assert_eq!(dir_entries(dir.path()), vec!["data.json"]);
    }

    #[test]
    fn create_new_fails_with_already_exists_without_clobbering_or_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("recovery.json");

        let written = atomic_write_bytes(
            &target,
            Some(".recovery-"),
            b"original bytes",
            ReplaceMode::CreateNew,
        )
        .unwrap();
        assert_eq!(written, 14);
        assert_eq!(dir_entries(dir.path()), vec!["recovery.json"]);

        let err = atomic_write_bytes(
            &target,
            Some(".recovery-"),
            b"replacement bytes",
            ReplaceMode::CreateNew,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"original bytes");
        assert_eq!(dir_entries(dir.path()), vec!["recovery.json"]);
    }

    #[test]
    fn missing_parent_directory_returns_error_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("missing").join("file.txt");

        let err =
            atomic_write_bytes(&target, None, b"payload", ReplaceMode::Overwrite).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(dir_entries(dir.path()).is_empty());
    }

    #[test]
    fn atomic_write_bytes_with_mode_writes_and_sets_mode() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secret.toml");

        let written = atomic_write_bytes_with_mode(
            &target,
            Some(".secret.pending-"),
            b"secret payload",
            ReplaceMode::Overwrite,
            Some(0o600),
        )
        .unwrap();
        assert_eq!(written, 14);
        assert_eq!(std::fs::read(&target).unwrap(), b"secret payload");
        assert_eq!(dir_entries(dir.path()), vec!["secret.toml"]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);

            atomic_write_bytes_with_mode(
                &target,
                Some(".secret.pending-"),
                b"updated",
                ReplaceMode::Overwrite,
                Some(0o640),
            )
            .unwrap();
            let updated_mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(updated_mode, 0o640);
        }
    }
}
