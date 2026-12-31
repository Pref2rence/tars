//! Windows handle-pinned workspace filesystem access without `unsafe`.
//!
//! Uses Win32 `FILE_FLAG_OPEN_REPARSE_POINT` + `FILE_FLAG_BACKUP_SEMANTICS` via
//! safe `std::os::windows::fs::OpenOptionsExt` and handle metadata queries via
//! `winapi_util::file::information` (`GetFileInformationByHandle`) to enforce
//! symlink/junction rejection, same-volume containment, NTFS 64-bit file
//! identity `(volume_serial_number, file_index)`, and atomic writes.
//!
//! Limitation: because safe Rust cannot call `NtCreateFile` with a
//! `RootDirectory` handle, `WorkspaceDir` omits `FILE_SHARE_DELETE` only on the
//! currently opened directory itself, not on every ancestor directory. Child
//! opens join onto `WorkspaceDir::path`, so concurrent ancestor-directory
//! renames are not prevented as strongly as Unix `openat` directory descriptors.

use super::{
    AtomicWriteError, EntryKind, FileIdentity, FileStat, FileVersion, Workspace, WorkspaceError,
    WorkspacePathCandidate,
};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;

const FILE_ATTRIBUTE_READONLY: u64 = 0x0000_0001;
const FILE_ATTRIBUTE_DIRECTORY: u64 = 0x0000_0010;
const FILE_ATTRIBUTE_REPARSE_POINT: u64 = 0x0000_0400;

const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// Difference between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01) in 100ns ticks.
const WINDOWS_TO_UNIX_EPOCH_100NS: i64 = 116_444_736_000_000_000;

/// Reserved Windows DOS device names (ASCII case-insensitive, bare or with any extension).
const RESERVED_DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Pinned directory handle on Windows.
///
/// Holds an open directory handle without `FILE_SHARE_DELETE` so the directory
/// cannot be renamed or swapped for a symlink/junction while an operation uses it.
pub struct WorkspaceDir {
    pub(crate) path: PathBuf,
    _handle: std::fs::File,
}

/// One directory entry produced by [`Workspace::read_dir`].
pub struct WorkspaceDirEntry {
    /// Entry file name (or `Err(lossy_name)` when non-UTF-8).
    pub name: Result<String, String>,
    /// No-follow classification of the entry.
    pub kind: EntryKind,
    /// Raw entry type string for `list_directory` (`"file"`, `"directory"`, `"symlink"`, `"other"`).
    pub list_kind: &'static str,
}

/// Iterator over entries in a pinned Windows directory.
pub struct WorkspaceDirIter {
    inner: std::fs::ReadDir,
    device: u64,
    _dir: WorkspaceDir,
}

impl Iterator for WorkspaceDirIter {
    type Item = Result<WorkspaceDirEntry, WorkspaceError>;

    fn next(&mut self) -> Option<Self::Item> {
        let entry = match self.inner.next()? {
            Ok(entry) => entry,
            Err(err) => return Some(Err(WorkspaceError::Io(err))),
        };
        let os_name = entry.file_name();
        let name = match os_name.to_str() {
            Some(s) => Ok(s.to_owned()),
            None => Err(os_name.to_string_lossy().into_owned()),
        };
        let path = entry.path();
        let (kind, list_kind) = match classify_path_nofollow(&path, self.device) {
            Ok(pair) => pair,
            Err(err) => return Some(Err(err)),
        };
        Some(Ok(WorkspaceDirEntry {
            name,
            kind,
            list_kind,
        }))
    }
}

fn classify_path_nofollow(
    path: &Path,
    expected_device: u64,
) -> Result<(EntryKind, &'static str), WorkspaceError> {
    let meta = std::fs::symlink_metadata(path).map_err(WorkspaceError::Io)?;
    use std::os::windows::fs::MetadataExt;
    let attrs = meta.file_attributes() as u64;
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        let list_kind = if meta.file_type().is_symlink() {
            "symlink"
        } else {
            "other"
        };
        return Ok((EntryKind::Other, list_kind));
    }
    if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        // Verify directory stays on the pinned workspace volume without following reparse points.
        let (handle, info) = open_dir_handle(path, true)?;
        drop(handle);
        if info.volume_serial_number() != expected_device {
            return Err(WorkspaceError::Forbidden);
        }
        return Ok((EntryKind::Directory, "directory"));
    }
    if meta.file_type().is_file() {
        return Ok((EntryKind::RegularFile, "file"));
    }
    Ok((EntryKind::Other, "other"))
}

/// Reject Windows reserved device names, alternate data streams, and trailing dots/spaces.
pub(crate) fn validate_windows_component(name: &str) -> Result<(), WorkspaceError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains([':', '\\', '/', '\0'])
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        return Err(WorkspaceError::InvalidPath);
    }
    // Win32 strips trailing spaces from the base name before the first dot, so
    // names like `CON .txt` still resolve to the reserved `CON` device.
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    if RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err(WorkspaceError::Forbidden);
    }
    Ok(())
}

/// Strip a Windows `\\?\` verbatim disk prefix (`\\?\C:\foo` -> `C:\foo`) when present.
pub(crate) fn strip_verbatim_disk_prefix(path: &Path) -> PathBuf {
    let raw = path.as_os_str().to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// Normalize a Windows drive/UNC prefix into an uppercase comparison key.
pub(crate) fn normalized_prefix_key(prefix: Prefix<'_>) -> Option<String> {
    match prefix {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            Some(format!("{}:", (drive as char).to_ascii_uppercase()))
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(format!(
            "\\\\{}\\{}",
            server.to_string_lossy().to_ascii_lowercase(),
            share.to_string_lossy().to_ascii_lowercase()
        )),
        _ => None,
    }
}

fn open_dir_handle(
    path: &Path,
    allow_delete_share: bool,
) -> Result<(std::fs::File, winapi_util::file::Information), WorkspaceError> {
    let share = if allow_delete_share {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(WorkspaceError::Io)?;
    let info = winapi_util::file::information(&file).map_err(WorkspaceError::Io)?;
    let attrs = info.file_attributes();
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        return Err(WorkspaceError::Forbidden);
    }
    Ok((file, info))
}

fn open_file_handle(
    path: &Path,
) -> Result<(std::fs::File, winapi_util::file::Information), WorkspaceError> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(WorkspaceError::Io)?;
    let info = winapi_util::file::information(&file).map_err(WorkspaceError::Io)?;
    let attrs = info.file_attributes();
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(WorkspaceError::Forbidden);
    }
    if !file
        .metadata()
        .map_err(WorkspaceError::Io)?
        .file_type()
        .is_file()
    {
        return Err(WorkspaceError::Forbidden);
    }
    Ok((file, info))
}

fn filetime_to_unix(ticks_100ns: u64) -> (i64, u32) {
    let signed = i64::try_from(ticks_100ns).unwrap_or(i64::MAX);
    let unix_100ns = signed.saturating_sub(WINDOWS_TO_UNIX_EPOCH_100NS);
    let secs = unix_100ns.div_euclid(10_000_000);
    let rem = unix_100ns.rem_euclid(10_000_000);
    (secs, (rem * 100) as u32)
}

pub(crate) fn file_stat_from_info(info: &winapi_util::file::Information) -> FileStat {
    let (mtime_secs, mtime_nanos) = info
        .last_write_time()
        .map(filetime_to_unix)
        .unwrap_or((0, 0));
    let mode = if (info.file_attributes() & FILE_ATTRIBUTE_READONLY) != 0 {
        0o444
    } else {
        0o644
    };
    FileStat {
        identity: FileIdentity {
            dev: info.volume_serial_number(),
            ino: info.file_index(),
        },
        size: info.file_size(),
        mtime_secs,
        mtime_nanos,
        mode,
    }
}

pub(crate) fn open_workspace(path: &Path) -> Result<Arc<Workspace>, WorkspaceError> {
    if !path.is_absolute() {
        return Err(WorkspaceError::InvalidPath);
    }
    let clean = strip_verbatim_disk_prefix(path);
    let mut current_path = PathBuf::new();
    let mut prefix_seen = false;
    let mut root_dir_seen = false;
    let mut last_handle: Option<(std::fs::File, winapi_util::file::Information)> = None;

    for part in clean.components() {
        match part {
            Component::Prefix(prefix) => {
                if normalized_prefix_key(prefix.kind()).is_none() {
                    return Err(WorkspaceError::InvalidPath);
                }
                current_path.push(part.as_os_str());
                prefix_seen = true;
            }
            Component::RootDir => {
                current_path.push(part.as_os_str());
                root_dir_seen = true;
                last_handle = Some(open_dir_handle(&current_path, true)?);
            }
            Component::CurDir => {}
            Component::Normal(name) => {
                if !prefix_seen || !root_dir_seen {
                    return Err(WorkspaceError::InvalidPath);
                }
                let name_str = name.to_str().ok_or(WorkspaceError::InvalidPath)?;
                validate_windows_component(name_str)?;
                current_path.push(name);
                last_handle = Some(open_dir_handle(&current_path, true)?);
            }
            Component::ParentDir => return Err(WorkspaceError::InvalidPath),
        }
    }

    let (root_handle, info) = last_handle.ok_or(WorkspaceError::InvalidPath)?;
    Ok(Arc::new(Workspace {
        _root_handle: root_handle,
        device: info.volume_serial_number(),
        root_index: info.file_index(),
        root_path: Some(current_path),
    }))
}

struct TempFileCleanup {
    path: PathBuf,
    active: bool,
}

impl TempFileCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Workspace {
    /// Open a pinned handle to the workspace root directory, verifying it was not replaced.
    pub fn root_dir(&self) -> Result<WorkspaceDir, WorkspaceError> {
        let root_path = self.root_path.as_deref().ok_or(WorkspaceError::Forbidden)?;
        let (handle, info) = open_dir_handle(root_path, false)?;
        if info.volume_serial_number() != self.device || info.file_index() != self.root_index {
            return Err(WorkspaceError::Forbidden);
        }
        Ok(WorkspaceDir {
            path: root_path.to_path_buf(),
            _handle: handle,
        })
    }

    /// Open a subdirectory chain relative to the pinned workspace root without following links.
    pub fn directory(&self, path: &str) -> Result<WorkspaceDir, WorkspaceError> {
        let mut current = self.root_dir()?;
        for name in Self::components(path)? {
            current = self.child_directory(&current, &name)?;
        }
        Ok(current)
    }

    /// Open a direct child directory under `parent` without following links or crossing volumes.
    pub fn child_directory(
        &self,
        parent: &WorkspaceDir,
        name: &str,
    ) -> Result<WorkspaceDir, WorkspaceError> {
        if name == "." {
            let (handle, info) = open_dir_handle(&parent.path, false)?;
            if info.volume_serial_number() != self.device {
                return Err(WorkspaceError::Forbidden);
            }
            return Ok(WorkspaceDir {
                path: parent.path.clone(),
                _handle: handle,
            });
        }
        validate_windows_component(name)?;
        let child_path = parent.path.join(name);
        let (handle, info) = open_dir_handle(&child_path, false)?;
        if info.volume_serial_number() != self.device {
            return Err(WorkspaceError::Forbidden);
        }
        Ok(WorkspaceDir {
            path: child_path,
            _handle: handle,
        })
    }

    /// Open a workspace-relative regular file without following links or crossing volumes.
    pub fn file(&self, path: &str) -> Result<std::fs::File, WorkspaceError> {
        let mut parts = Self::components(path)?;
        let name = parts.pop().ok_or(WorkspaceError::Forbidden)?;
        let parent = self.parent_directory(&parts)?;
        self.child_file(&parent, &name)
    }

    /// Open a direct child regular file under `parent` without following links or crossing volumes.
    pub fn child_file(
        &self,
        parent: &WorkspaceDir,
        name: &str,
    ) -> Result<std::fs::File, WorkspaceError> {
        validate_windows_component(name)?;
        let child_path = parent.path.join(name);
        let (file, info) = open_file_handle(&child_path)?;
        if info.volume_serial_number() != self.device {
            return Err(WorkspaceError::Forbidden);
        }
        Ok(file)
    }

    /// Read entries of a pinned directory without following symbolic links or junctions.
    pub fn read_dir(&self, dir: WorkspaceDir) -> Result<WorkspaceDirIter, WorkspaceError> {
        let inner = std::fs::read_dir(&dir.path).map_err(WorkspaceError::Io)?;
        Ok(WorkspaceDirIter {
            inner,
            device: self.device,
            _dir: dir,
        })
    }

    /// Query cross-platform [`FileStat`] metadata from an already-open regular file handle.
    pub fn file_stat(file: &std::fs::File) -> Result<FileStat, WorkspaceError> {
        let info = winapi_util::file::information(file).map_err(WorkspaceError::Io)?;
        Ok(file_stat_from_info(&info))
    }

    /// Ensure every parent component exists, creating missing directories from the root handle.
    pub fn ensure_parent_directory(
        &self,
        components: &[String],
    ) -> Result<WorkspaceDir, WorkspaceError> {
        let mut current = self.root_dir()?;
        for name in components {
            validate_windows_component(name)?;
            let next_path = current.path.join(name);
            match std::fs::create_dir(&next_path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(WorkspaceError::Io(err)),
            }
            current = self.child_directory(&current, name)?;
        }
        Ok(current)
    }

    /// Open an existing parent directory chain relative to the workspace root.
    pub fn parent_directory(&self, components: &[String]) -> Result<WorkspaceDir, WorkspaceError> {
        let mut current = self.root_dir()?;
        for name in components {
            current = self.child_directory(&current, name)?;
        }
        Ok(current)
    }

    /// Atomically write content to a file inside a pinned Windows parent directory.
    pub fn atomic_write<E, F>(
        &self,
        parent_dir: &WorkspaceDir,
        file_name: &str,
        content: &[u8],
        existing_mode: Option<u32>,
        expected_version: Option<FileVersion>,
        check_cancel: F,
    ) -> Result<FileVersion, AtomicWriteError<E>>
    where
        F: FnOnce() -> Result<(), E>,
    {
        validate_windows_component(file_name).map_err(AtomicWriteError::Workspace)?;
        let temp_name = format!(".tars-write-{}.tmp", uuid::Uuid::now_v7());
        let temp_path = parent_dir.path.join(&temp_name);
        let target_path = parent_dir.path.join(file_name);

        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&temp_path)
            .map_err(|err| AtomicWriteError::Workspace(WorkspaceError::Io(err)))?;
        let mut cleanup = TempFileCleanup::new(temp_path.clone());

        file.write_all(content)
            .map_err(|err| AtomicWriteError::Workspace(WorkspaceError::Io(err)))?;
        file.sync_all()
            .map_err(|err| AtomicWriteError::Workspace(WorkspaceError::Io(err)))?;

        let stat = Self::file_stat(&file).map_err(AtomicWriteError::Workspace)?;
        let version = FileVersion::from_file_stat(&stat, content);
        // Close handle before rename/hard_link on Windows.
        drop(file);

        check_cancel().map_err(AtomicWriteError::CancelledOrTimedOut)?;

        if let Some(expected) = expected_version {
            let target_stat = match open_file_handle(&target_path) {
                Ok((target_file, info)) => {
                    drop(target_file);
                    if info.volume_serial_number() != self.device {
                        return Err(AtomicWriteError::TargetChanged);
                    }
                    file_stat_from_info(&info)
                }
                Err(WorkspaceError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                    return Err(AtomicWriteError::TargetChanged);
                }
                Err(WorkspaceError::Forbidden) => return Err(AtomicWriteError::TargetChanged),
                Err(err) => return Err(AtomicWriteError::Workspace(err)),
            };
            if target_stat.identity != expected.identity()
                || target_stat.size != expected.size
                || target_stat.mtime_secs != expected.mtime_secs
                || target_stat.mtime_nanos != expected.mtime_nanos
            {
                return Err(AtomicWriteError::TargetChanged);
            }
        }

        if existing_mode.is_some() {
            // Verify target is not a reparse point before replacing; fail closed on unexpected errors.
            match std::fs::symlink_metadata(&target_path) {
                Ok(meta) => {
                    use std::os::windows::fs::MetadataExt;
                    if (meta.file_attributes() as u64 & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                        return Err(AtomicWriteError::TargetChanged);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(AtomicWriteError::Workspace(WorkspaceError::Io(err))),
            }
            std::fs::rename(&temp_path, &target_path)
                .map_err(|err| AtomicWriteError::Workspace(WorkspaceError::Io(err)))?;
        } else {
            // `hard_link` atomically fails with `AlreadyExists` if target already exists on NTFS.
            match std::fs::hard_link(&temp_path, &target_path) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&temp_path);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(AtomicWriteError::AlreadyExists);
                }
                Err(err) => {
                    return Err(AtomicWriteError::Workspace(WorkspaceError::Io(err)));
                }
            }
        }

        cleanup.disarm();
        Ok(version)
    }

    /// Read a workspace-relative regular file's bytes (up to `max_bytes`), mode, and [`FileVersion`].
    pub fn read_file_bytes_and_mode(
        &self,
        rel_path: &str,
        max_bytes: usize,
    ) -> Result<Option<(Vec<u8>, u32, FileVersion)>, WorkspaceError> {
        let components = Self::components(rel_path)?;
        let Some((file_name, parent_components)) = components.split_last() else {
            return Err(WorkspaceError::Forbidden);
        };
        let parent_dir = match self.parent_directory(parent_components) {
            Ok(dir) => dir,
            Err(WorkspaceError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        let file = match self.child_file(&parent_dir, file_name) {
            Ok(file) => file,
            Err(WorkspaceError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        let stat = Self::file_stat(&file)?;
        let mut bytes = Vec::new();
        file.take(max_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(WorkspaceError::Io)?;
        if bytes.len() > max_bytes {
            return Err(WorkspaceError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file '{rel_path}' exceeds {max_bytes}-byte limit"),
            )));
        }
        let version = FileVersion::from_file_stat(&stat, &bytes);
        Ok(Some((bytes, stat.mode, version)))
    }

    /// Unlink a workspace-relative regular file without following symbolic links or junctions.
    pub fn unlink_relative_file(&self, rel_path: &str) -> Result<(), WorkspaceError> {
        let components = Self::components(rel_path)?;
        let Some((file_name, parent_components)) = components.split_last() else {
            return Err(WorkspaceError::Forbidden);
        };
        validate_windows_component(file_name)?;
        let parent_dir = self.parent_directory(parent_components)?;
        let target_path = parent_dir.path.join(file_name);
        let (file, info) = open_file_handle(&target_path)?;
        if info.volume_serial_number() != self.device {
            return Err(WorkspaceError::Forbidden);
        }
        drop(file);
        std::fs::remove_file(&target_path).map_err(WorkspaceError::Io)?;
        Ok(())
    }
}

pub(crate) fn complete_workspace_paths_windows(
    root: &Path,
    prefix: &str,
    limit: usize,
) -> Vec<WorkspacePathCandidate> {
    let (dir_parts, name_prefix) = match prefix.rfind('/') {
        Some(slash) => {
            let dir_part = &prefix[..slash];
            if dir_part.is_empty() {
                return Vec::new();
            }
            let Ok(parts) = Workspace::components(dir_part) else {
                return Vec::new();
            };
            if Workspace::vcs_metadata_component(&parts).is_some() {
                return Vec::new();
            }
            (parts, &prefix[slash + 1..])
        }
        None => (Vec::new(), prefix),
    };
    if name_prefix == ".." {
        return Vec::new();
    }
    let Ok(ws) = Workspace::open(root) else {
        return Vec::new();
    };
    let Ok(dir) = ws.parent_directory(&dir_parts) else {
        return Vec::new();
    };
    let Ok(iter) = ws.read_dir(dir) else {
        return Vec::new();
    };
    let dir_prefix = if dir_parts.is_empty() {
        String::new()
    } else {
        format!("{}/", dir_parts.join("/"))
    };
    let mut results = Vec::new();
    for entry in iter.flatten() {
        let Ok(name) = entry.name else {
            continue;
        };
        if Workspace::is_vcs_metadata_name(&name) || !name.starts_with(name_prefix) {
            continue;
        }
        let is_dir = match entry.kind {
            EntryKind::RegularFile => false,
            EntryKind::Directory => true,
            EntryKind::Other => continue,
        };
        results.push(WorkspacePathCandidate {
            relative_path: format!("{dir_prefix}{name}"),
            is_dir,
        });
    }
    results.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    results.truncate(limit);
    results
}

const MAX_SEARCH_DEPTH: usize = 8;
const MAX_SEARCH_VISITED: usize = 2_000;

pub(crate) fn search_workspace_paths_windows(
    root: &Path,
    query: &str,
    limit: usize,
) -> Vec<WorkspacePathCandidate> {
    let Ok(ws) = Workspace::open(root) else {
        return Vec::new();
    };
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((Vec::<String>::new(), 0usize));

    let mut visited = 0usize;
    let mut collected: Vec<(WorkspacePathCandidate, usize)> = Vec::new();

    while let Some((dir_parts, depth)) = queue.pop_front() {
        if visited >= MAX_SEARCH_VISITED {
            break;
        }
        let Ok(dir) = ws.parent_directory(&dir_parts) else {
            continue;
        };
        let Ok(iter) = ws.read_dir(dir) else {
            continue;
        };
        let dir_prefix = if dir_parts.is_empty() {
            String::new()
        } else {
            format!("{}/", dir_parts.join("/"))
        };
        let mut local_entries: Vec<(String, bool)> = Vec::new();
        for entry in iter {
            if visited >= MAX_SEARCH_VISITED {
                break;
            }
            let Ok(entry) = entry else {
                continue;
            };
            visited += 1;
            let Ok(name) = entry.name else {
                continue;
            };
            if Workspace::is_vcs_metadata_name(&name) {
                continue;
            }
            let is_dir = match entry.kind {
                EntryKind::RegularFile => false,
                EntryKind::Directory => true,
                EntryKind::Other => continue,
            };
            local_entries.push((name, is_dir));
        }
        local_entries.sort_by(|a, b| a.0.cmp(&b.0));
        let child_depth = depth + 1;
        for (name, is_dir) in local_entries {
            let relative_path = format!("{dir_prefix}{name}");
            collected.push((
                WorkspacePathCandidate {
                    relative_path,
                    is_dir,
                },
                child_depth,
            ));
            if is_dir && child_depth < MAX_SEARCH_DEPTH {
                let mut next_parts = dir_parts.clone();
                next_parts.push(name);
                queue.push_back((next_parts, child_depth));
            }
        }
    }

    if query.is_empty() {
        collected.sort_by(|(a, a_depth), (b, b_depth)| {
            a_depth
                .cmp(b_depth)
                .then_with(|| a.relative_path.cmp(&b.relative_path))
        });
        return collected
            .into_iter()
            .take(limit)
            .map(|(candidate, _)| candidate)
            .collect();
    }

    let query_lower = query.to_lowercase();
    let mut ranked: Vec<(u8, usize, WorkspacePathCandidate)> = collected
        .into_iter()
        .filter_map(|(candidate, depth)| {
            let rel_lower = candidate.relative_path.to_lowercase();
            if !rel_lower.contains(&query_lower) {
                return None;
            }
            let basename_lower = candidate
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&candidate.relative_path)
                .to_lowercase();
            let tier = if basename_lower.starts_with(&query_lower) {
                0
            } else if rel_lower.starts_with(&query_lower) {
                1
            } else if basename_lower.contains(&query_lower) {
                2
            } else {
                3
            };
            Some((tier, depth, candidate))
        })
        .collect();
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.relative_path.cmp(&b.2.relative_path))
    });
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, candidate)| candidate)
        .collect()
}
