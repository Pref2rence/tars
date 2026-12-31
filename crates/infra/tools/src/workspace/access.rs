// Workspace tools run on Unix and Windows; elsewhere this code is compiled but unused.
#![cfg_attr(
    not(any(unix, windows)),
    allow(dead_code, unused_imports, unused_variables)
)]
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
#[cfg(any(unix, windows))]
use tars_kernel::workspace_path::FileIdentity;

/// Platform-specific pinned directory handle (`OwnedFd` on Unix, pinned handle on Windows).
#[cfg(unix)]
pub type WorkspaceDir = rustix::fd::OwnedFd;

/// Cross-platform regular file metadata extracted from an open file handle.
#[cfg(any(unix, windows))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStat {
    /// Filesystem identity `(dev, ino)` or `(volume_serial_number, file_index)`.
    pub identity: FileIdentity,
    /// File size in bytes.
    pub size: u64,
    /// Last modification timestamp in whole seconds since the Unix epoch.
    pub mtime_secs: i64,
    /// Sub-second nanosecond component of the last modification timestamp.
    pub mtime_nanos: u32,
    /// File permission mode bits (Unix `st_mode & 0o7777`, or `0o644`/`0o444` on Windows).
    pub mode: u32,
}

#[cfg(unix)]
impl FileStat {
    pub(crate) fn from_unix_stat(stat: &rustix::fs::Stat) -> Self {
        // `st_mode` is `u16` on macOS and `u32` on Linux.
        #[allow(clippy::unnecessary_cast)]
        let mode = (stat.st_mode as u32) & 0o7777;
        Self {
            identity: super::write::file_identity_from_stat(stat),
            size: u64::try_from(stat.st_size).unwrap_or(0),
            mtime_secs: stat.st_mtime,
            mtime_nanos: stat.st_mtime_nsec as u32,
            mode,
        }
    }
}

/// One directory entry produced by [`Workspace::read_dir`].
#[cfg(unix)]
pub struct WorkspaceDirEntry {
    /// Entry file name (or `Err(lossy_name)` when non-UTF-8).
    pub name: Result<String, String>,
    /// No-follow classification of the entry.
    pub kind: EntryKind,
    /// Raw entry type string for `list_directory` (`"file"`, `"directory"`, `"symlink"`, `"other"`).
    pub list_kind: &'static str,
}

/// Iterator over entries in a pinned Unix directory.
#[cfg(unix)]
pub struct WorkspaceDirIter<'a> {
    workspace: &'a Workspace,
    dir: rustix::fs::Dir,
}

#[cfg(unix)]
impl Iterator for WorkspaceDirIter<'_> {
    type Item = Result<WorkspaceDirEntry, WorkspaceError>;

    fn next(&mut self) -> Option<Self::Item> {
        use rustix::fs::FileType;
        loop {
            let entry = match self.dir.read()? {
                Ok(entry) => entry,
                Err(err) => return Some(Err(map_errno(err))),
            };
            let name_cstr = entry.file_name();
            if name_cstr.to_bytes() == b"." || name_cstr.to_bytes() == b".." {
                continue;
            }
            let name = match name_cstr.to_str() {
                Ok(s) => Ok(s.to_owned()),
                Err(_) => Err(name_cstr.to_string_lossy().into_owned()),
            };
            let hint = entry.file_type();
            let list_kind = match hint {
                FileType::RegularFile => "file",
                FileType::Directory => "directory",
                FileType::Symlink => "symlink",
                _ => "other",
            };
            let kind = match self.dir.fd() {
                Ok(fd) => match self.workspace.entry_kind_nofollow(fd, name_cstr, hint) {
                    Ok(kind) => kind,
                    Err(err) => return Some(Err(err)),
                },
                Err(err) => return Some(Err(map_errno(err))),
            };
            return Some(Ok(WorkspaceDirEntry {
                name,
                kind,
                list_kind,
            }));
        }
    }
}

/// A selected root resource, pinned for the lifetime of an open session.
pub struct Workspace {
    /// Pinned root directory descriptor on Unix.
    #[cfg(unix)]
    pub root: rustix::fd::OwnedFd,
    #[cfg(unix)]
    pub(super) device: rustix::fs::Dev,
    #[cfg(windows)]
    pub(super) _root_handle: std::fs::File,
    #[cfg(windows)]
    pub(super) device: u64,
    #[cfg(windows)]
    pub(super) root_index: u64,
    pub(super) root_path: Option<PathBuf>,
}

/// Classification of a directory entry without following symbolic links.
#[cfg(any(unix, windows))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// Regular file on the pinned workspace device.
    RegularFile,
    /// Directory (device verified when opened via [`Workspace::child_directory`]).
    Directory,
    /// Symbolic link, FIFO, socket, device node, or other non-regular entry.
    Other,
}

/// An access constraint or filesystem failure.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    /// Path syntax is outside the selected relative namespace.
    #[error("path must be a bounded relative path without parent components")]
    InvalidPath,
    /// Links, mount device changes and special files are forbidden.
    #[error("symbolic links, device boundaries and special files are not accessible")]
    Forbidden,
    /// The platform has no implemented safe workspace access mechanism.
    #[error("workspace tools require handle-relative filesystem access")]
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    UnsupportedPlatform,
    /// An ordinary filesystem failure occurred.
    #[error("workspace I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

impl Workspace {
    /// Open an absolute physical root directory without following links in any
    /// component. Configuration may resolve a user-selected alias before freezing
    /// this path; reopening must use the frozen physical path.
    pub fn open(path: &Path) -> Result<Arc<Self>, WorkspaceError> {
        if !path.is_absolute() {
            return Err(WorkspaceError::InvalidPath);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{Mode, OFlags, fstat, open, openat};
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let mut root = open("/", flags, Mode::empty()).map_err(map_errno)?;
            let mut normalized_root = PathBuf::from("/");
            for part in path.components() {
                match part {
                    Component::RootDir | Component::CurDir => {}
                    Component::Normal(name) => {
                        root = openat(&root, name, flags, Mode::empty()).map_err(map_errno)?;
                        normalized_root.push(name);
                    }
                    _ => return Err(WorkspaceError::InvalidPath),
                }
            }
            let device = fstat(&root).map_err(map_errno)?.st_dev;
            Ok(Arc::new(Self {
                root,
                device,
                root_path: Some(normalized_root),
            }))
        }
        #[cfg(target_os = "windows")]
        {
            super::windows_fs::open_workspace(path)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        Err(WorkspaceError::UnsupportedPlatform)
    }

    /// A detached handle for command-tool tests on a platform without
    /// workspace access.
    #[cfg(all(
        any(test, feature = "test-support"),
        not(any(target_os = "linux", target_os = "macos", target_os = "windows"))
    ))]
    pub fn detached_for_command_tests() -> Arc<Self> {
        Arc::new(Self { root_path: None })
    }

    /// Physical root path pinned when opening this workspace, if backed by a directory.
    pub fn root_path(&self) -> Option<&Path> {
        self.root_path.as_deref()
    }

    /// Normalize a user/model-supplied path that may be workspace-relative or an
    /// absolute path inside `workspace_root` into a clean workspace-relative
    /// path (`"."` or `"a/b"`), rejecting parent traversal (`..`) and paths outside
    /// `workspace_root`.
    pub fn normalize_path_against_root(
        workspace_root: Option<&Path>,
        raw: &str,
    ) -> Result<String, Cow<'static, str>> {
        if raw.is_empty() || raw.len() > 4096 || raw.contains('\0') {
            return Err(Cow::Borrowed("invalid workspace path"));
        }
        let candidate = Path::new(raw);
        if !candidate.is_absolute() {
            if raw.contains('\\') {
                return Err(Cow::Borrowed("invalid workspace path"));
            }
            let parts = Self::components(raw)
                .map_err(|_| Cow::Borrowed("invalid workspace-relative path"))?;
            return Ok(if parts.is_empty() {
                ".".to_owned()
            } else {
                parts.join("/")
            });
        }
        #[cfg(not(windows))]
        if raw.contains('\\') {
            return Err(Cow::Borrowed("invalid workspace path"));
        }
        let Some(root) = workspace_root else {
            return Err(Cow::Borrowed("invalid workspace-relative path"));
        };
        #[cfg(windows)]
        let mut root_prefix: Option<String> = None;
        let mut root_parts = Vec::new();
        for part in root.components() {
            match part {
                #[cfg(windows)]
                Component::Prefix(prefix) => {
                    root_prefix = Some(
                        super::windows_fs::normalized_prefix_key(prefix.kind())
                            .ok_or(Cow::Borrowed("invalid workspace path"))?,
                    );
                }
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => root_parts.push(name),
                _ => return Err(Cow::Borrowed("invalid workspace path")),
            }
        }
        #[cfg(windows)]
        let mut raw_prefix: Option<String> = None;
        let mut raw_parts = Vec::new();
        for part in candidate.components() {
            match part {
                #[cfg(windows)]
                Component::Prefix(prefix) => {
                    raw_prefix = Some(
                        super::windows_fs::normalized_prefix_key(prefix.kind())
                            .ok_or(Cow::Borrowed("invalid workspace path"))?,
                    );
                }
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => raw_parts.push(name),
                _ => {
                    return Err(Cow::Borrowed(
                        "path contains parent traversal ('..') and cannot leave the workspace root",
                    ));
                }
            }
        }
        #[cfg(windows)]
        let prefix_matches = root_prefix == raw_prefix;
        #[cfg(not(windows))]
        let prefix_matches = true;

        #[cfg(windows)]
        let parts_match = raw_parts.len() >= root_parts.len()
            && raw_parts
                .iter()
                .zip(root_parts.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b));
        #[cfg(not(windows))]
        let parts_match = raw_parts.starts_with(&root_parts);

        if !prefix_matches || !parts_match {
            return Err(Cow::Owned(format!(
                "path '{}' is outside the workspace root '{}'; use a workspace-relative path or a path inside the workspace",
                raw,
                root.display()
            )));
        }
        let rel_parts = &raw_parts[root_parts.len()..];
        if rel_parts.is_empty() {
            return Ok(".".to_owned());
        }
        let mut joined = Vec::with_capacity(rel_parts.len());
        for part in rel_parts {
            joined.push(
                part.to_str()
                    .ok_or(Cow::Borrowed("invalid workspace path"))?,
            );
        }
        Ok(joined.join("/"))
    }

    /// Parse and validate a workspace-relative path into normalized components.
    pub fn components(path: &str) -> Result<Vec<String>, WorkspaceError> {
        tars_kernel::workspace_path::parse_workspace_components(path)
            .map_err(|_| WorkspaceError::InvalidPath)
    }

    /// Version-control metadata directory names that built-in tools never
    /// write or search.
    #[cfg(any(test, feature = "test-support"))]
    pub const VCS_METADATA: [&'static str; 4] = tars_kernel::workspace_path::VCS_METADATA;

    /// Whether a single path component names version-control metadata.
    ///
    /// The comparison ignores ASCII case because the default macOS filesystem
    /// does, so `.GIT` is the same directory as `.git`.
    pub fn is_vcs_metadata_name(name: &str) -> bool {
        tars_kernel::workspace_path::is_vcs_metadata_name(name)
    }

    /// The first component naming version-control metadata, if any.
    ///
    /// The comparison ignores ASCII case because the default macOS filesystem
    /// does, so `.GIT/config` is the same file as `.git/config`.
    pub fn vcs_metadata_component(components: &[String]) -> Option<&str> {
        tars_kernel::workspace_path::vcs_metadata_component(components)
    }

    /// Classify a directory entry without following symbolic links.
    ///
    /// When the filesystem does not provide `d_type` (`FileType::Unknown`),
    /// falls back to `statat(..., SYMLINK_NOFOLLOW)` and verifies the entry
    /// remains on the pinned workspace device.
    #[cfg(unix)]
    pub fn entry_kind_nofollow(
        &self,
        parent: impl rustix::fd::AsFd,
        name: &std::ffi::CStr,
        hint: rustix::fs::FileType,
    ) -> Result<EntryKind, WorkspaceError> {
        use rustix::fs::{AtFlags, FileType, statat};
        match hint {
            FileType::RegularFile => Ok(EntryKind::RegularFile),
            FileType::Directory => Ok(EntryKind::Directory),
            FileType::Unknown => {
                let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(map_errno)?;
                if stat.st_dev != self.device {
                    return Err(WorkspaceError::Forbidden);
                }
                match FileType::from_raw_mode(stat.st_mode) {
                    FileType::RegularFile => Ok(EntryKind::RegularFile),
                    FileType::Directory => Ok(EntryKind::Directory),
                    _ => Ok(EntryKind::Other),
                }
            }
            _ => Ok(EntryKind::Other),
        }
    }

    /// Open a pinned handle to the workspace root directory.
    #[cfg(unix)]
    pub fn root_dir(&self) -> Result<WorkspaceDir, WorkspaceError> {
        self.child_directory(&self.root, ".")
    }

    /// Read entries of a pinned directory without following symbolic links.
    #[cfg(unix)]
    pub fn read_dir(&self, dir: WorkspaceDir) -> Result<WorkspaceDirIter<'_>, WorkspaceError> {
        let dir = rustix::fs::Dir::new(dir).map_err(map_errno)?;
        Ok(WorkspaceDirIter {
            workspace: self,
            dir,
        })
    }

    /// Query cross-platform [`FileStat`] metadata from an already-open regular file handle.
    #[cfg(unix)]
    pub fn file_stat(file: &std::fs::File) -> Result<FileStat, WorkspaceError> {
        let stat = rustix::fs::fstat(file).map_err(map_errno)?;
        Ok(FileStat::from_unix_stat(&stat))
    }

    /// Open a subdirectory chain relative to the pinned workspace root without following symlinks.
    #[cfg(unix)]
    pub fn directory(&self, path: &str) -> Result<rustix::fd::OwnedFd, WorkspaceError> {
        let mut current = self.child_directory(&self.root, ".")?;
        for name in Self::components(path)? {
            current = self.child_directory(&current, &name)?;
        }
        Ok(current)
    }

    /// Open a direct child directory under `parent` without following symlinks or crossing devices.
    #[cfg(unix)]
    pub fn child_directory(
        &self,
        parent: impl rustix::fd::AsFd,
        name: &str,
    ) -> Result<rustix::fd::OwnedFd, WorkspaceError> {
        use rustix::fs::{Mode, OFlags, openat};
        let fd = openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        self.check_device(&fd)?;
        Ok(fd)
    }

    /// Open a workspace-relative regular file without following symlinks or crossing devices.
    #[cfg(unix)]
    pub fn file(&self, path: &str) -> Result<std::fs::File, WorkspaceError> {
        let mut parts = Self::components(path)?;
        let name = parts.pop().ok_or(WorkspaceError::Forbidden)?;
        let parent = self.directory(&if parts.is_empty() {
            ".".into()
        } else {
            parts.join("/")
        })?;
        self.child_file(&parent, &name)
    }

    /// Open a direct child regular file under `parent` without following symlinks or crossing devices.
    #[cfg(unix)]
    pub fn child_file(
        &self,
        parent: &rustix::fd::OwnedFd,
        name: &str,
    ) -> Result<std::fs::File, WorkspaceError> {
        use rustix::fs::{FileType, Mode, OFlags, fstat, openat};
        // NONBLOCK prevents a replaced FIFO from blocking before its type can be checked.
        let fd = openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        self.check_device(&fd)?;
        if FileType::from_raw_mode(fstat(&fd).map_err(map_errno)?.st_mode) != FileType::RegularFile
        {
            return Err(WorkspaceError::Forbidden);
        }
        Ok(std::fs::File::from(fd))
    }

    #[cfg(unix)]
    fn check_device(&self, fd: &rustix::fd::OwnedFd) -> Result<(), WorkspaceError> {
        if rustix::fs::fstat(fd).map_err(map_errno)?.st_dev != self.device {
            return Err(WorkspaceError::Forbidden);
        }
        Ok(())
    }
}

/// Map a low-level `rustix::io::Errno` from pinned-fd traversal to [`WorkspaceError`].
#[cfg(unix)]
pub fn map_errno(error: rustix::io::Errno) -> WorkspaceError {
    if matches!(error, rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) {
        WorkspaceError::Forbidden
    } else {
        WorkspaceError::Io(error.into())
    }
}

/// One workspace-relative candidate returned by [`complete_workspace_paths`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePathCandidate {
    /// Workspace-relative path without a leading `./`.
    pub relative_path: String,
    /// Whether the entry is a directory on the pinned workspace device.
    pub is_dir: bool,
}

/// List bounded workspace-relative path completion candidates for `prefix` under `root`.
///
/// Uses handle-relative directory listing without following symbolic links, excludes VCS metadata
/// directories (`.git`, `.hg`, `.svn`, `.jj`, ASCII case-insensitive), rejects absolute paths,
/// parent traversal (`..`), NUL bytes, and backslashes, sorts results lexicographically, and
/// caps the output at `limit`. Returns an empty list on non-Unix platforms or invalid inputs.
pub fn complete_workspace_paths(
    root: &Path,
    prefix: &str,
    limit: usize,
) -> Vec<WorkspacePathCandidate> {
    if limit == 0 || prefix.len() > 4096 || prefix.contains('\0') || prefix.contains('\\') {
        return Vec::new();
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        complete_workspace_paths_unix(root, prefix, limit)
    }
    #[cfg(target_os = "windows")]
    {
        super::windows_fs::complete_workspace_paths_windows(root, prefix, limit)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (root, prefix, limit);
        Vec::new()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn complete_workspace_paths_unix(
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
    let Ok(mut dir_fd) = ws.child_directory(&ws.root, ".") else {
        return Vec::new();
    };
    for part in &dir_parts {
        let Ok(next_fd) = ws.child_directory(&dir_fd, part) else {
            return Vec::new();
        };
        dir_fd = next_fd;
    }
    let Ok(mut dir) = rustix::fs::Dir::new(dir_fd) else {
        return Vec::new();
    };
    let dir_prefix = if dir_parts.is_empty() {
        String::new()
    } else {
        format!("{}/", dir_parts.join("/"))
    };
    let mut results = Vec::new();
    while let Some(Ok(entry)) = dir.read() {
        let name_cstr = entry.file_name();
        if name_cstr.to_bytes() == b"." || name_cstr.to_bytes() == b".." {
            continue;
        }
        let Ok(name) = name_cstr.to_str() else {
            continue;
        };
        if Workspace::is_vcs_metadata_name(name) || !name.starts_with(name_prefix) {
            continue;
        }
        let Ok(fd) = dir.fd() else {
            break;
        };
        let Some(is_dir) = classify_entry_nofollow(&ws, fd, name_cstr, entry.file_type()) else {
            continue;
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_SEARCH_DEPTH: usize = 8;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_SEARCH_VISITED: usize = 2_000;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn classify_entry_nofollow(
    ws: &Workspace,
    dir_fd: impl rustix::fd::AsFd + Copy,
    name: &std::ffi::CStr,
    hint: rustix::fs::FileType,
) -> Option<bool> {
    use rustix::fs::{AtFlags, FileType, statat};

    let kind = ws.entry_kind_nofollow(dir_fd, name, hint).ok()?;
    match kind {
        EntryKind::RegularFile => Some(false),
        EntryKind::Directory => {
            if hint == FileType::Directory {
                let stat = statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
                if stat.st_dev != ws.device
                    || FileType::from_raw_mode(stat.st_mode) != FileType::Directory
                {
                    return None;
                }
            }
            Some(true)
        }
        EntryKind::Other => None,
    }
}

/// Recursively search bounded workspace-relative paths under `root` matching `query`.
///
/// Uses handle-relative traversal without following symbolic links, excludes VCS
/// metadata directories (`.git`, `.hg`, `.svn`, `.jj`, ASCII case-insensitive),
/// rejects absolute paths, parent traversal (`..`), NUL bytes, and backslashes,
/// enforces a bounded traversal budget (maximum depth 8 and 2,000 visited entries),
/// ranks basename/path prefix matches ahead of substring matches, and caps the
/// result count at `limit`. Returns an empty list on non-Unix platforms or invalid inputs.
pub fn search_workspace_paths(
    root: &Path,
    query: &str,
    limit: usize,
) -> Vec<WorkspacePathCandidate> {
    if limit == 0 || query.len() > 4096 || query.contains('\0') || query.contains('\\') {
        return Vec::new();
    }
    let mut normalized = query;
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest;
    }
    if normalized.starts_with('/')
        || normalized.split('/').any(|seg| seg == "..")
        || Path::new(normalized).components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Vec::new();
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        search_workspace_paths_unix(root, normalized, limit)
    }
    #[cfg(target_os = "windows")]
    {
        super::windows_fs::search_workspace_paths_windows(root, normalized, limit)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (root, normalized, limit);
        Vec::new()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn search_workspace_paths_unix(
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
        let Ok(mut dir_fd) = ws.child_directory(&ws.root, ".") else {
            continue;
        };
        let mut open_ok = true;
        for part in &dir_parts {
            match ws.child_directory(&dir_fd, part) {
                Ok(next_fd) => dir_fd = next_fd,
                Err(_) => {
                    open_ok = false;
                    break;
                }
            }
        }
        if !open_ok {
            continue;
        }
        let Ok(mut dir) = rustix::fs::Dir::new(dir_fd) else {
            continue;
        };
        let dir_prefix = if dir_parts.is_empty() {
            String::new()
        } else {
            format!("{}/", dir_parts.join("/"))
        };
        let mut local_entries: Vec<(String, bool)> = Vec::new();
        while visited < MAX_SEARCH_VISITED {
            let Some(Ok(entry)) = dir.read() else {
                break;
            };
            let name_cstr = entry.file_name();
            if name_cstr.to_bytes() == b"." || name_cstr.to_bytes() == b".." {
                continue;
            }
            visited += 1;
            let Ok(name) = name_cstr.to_str() else {
                continue;
            };
            if Workspace::is_vcs_metadata_name(name) {
                continue;
            }
            let Ok(fd) = dir.fd() else {
                break;
            };
            let Some(is_dir) = classify_entry_nofollow(&ws, fd, name_cstr, entry.file_type())
            else {
                continue;
            };
            local_entries.push((name.to_owned(), is_dir));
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
