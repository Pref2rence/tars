//! Consent-gated self-upgrade orchestration for the `tars` executable.
//!
//! Aligns with `install.sh` and `.github/workflows/release.yml`:
//! 1. Resolves the latest release tag via `{base_url}/releases/latest` redirects.
//! 2. Compares the remote SemVer against the running binary's compiled version.
//! 3. Verifies target directory writability before downloading.
//! 4. After explicit caller confirmation, downloads `SHA256SUMS.txt` and the
//!    platform `.tar.gz` (or `.zip` on Windows), verifies the archive SHA-256,
//!    extracts only `{stem}/tars` (or `tars.exe`), verifies `<tmp> --version`,
//!    and replaces the executable atomically (rename-aside on Windows).

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use tars_tools::release_download::{
    BoxedTransportError, ReleaseClientConfig, ReleaseExtractError, ReleaseHttpClient,
    ReleaseProxyConfig, ReleaseTransferError, default_github_release_hosts, extract_release_binary,
    extract_release_binary_zip, resolve_release_redirect_path, retry_executable_busy,
};

/// Default GitHub release base URL for TARS downloads.
pub(super) const DEFAULT_RELEASE_BASE_URL: &str = "https://github.com/Pref2rence/tars";

/// Maximum size accepted for `SHA256SUMS.txt`.
const MAX_CHECKSUMS_BYTES: u64 = 256 * 1024;

/// Maximum compressed release archive size accepted (64 MiB).
const MAX_RELEASE_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum decompressed `tars` binary size accepted (128 MiB).
const MAX_EXTRACTED_BINARY_BYTES: u64 = 128 * 1024 * 1024;

/// Executable filename inside the release archive and on disk.
const TARS_BINARY: &str = if cfg!(windows) { "tars.exe" } else { "tars" };

/// Outcome of checking whether a newer TARS release is available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UpdateCheck {
    /// Compiled version of the running `tars` binary (without leading `v`).
    pub(super) current_version: String,
    /// Resolved remote release tag (including leading `v`, e.g. `v0.4.0`).
    pub(super) latest_tag: String,
    /// Resolved remote semantic version (without leading `v`, e.g. `0.4.0`).
    pub(super) latest_version: String,
    /// Target triple for this host platform.
    pub(super) target: &'static str,
    /// Executable path that will be replaced if an update is applied.
    pub(super) install_path: PathBuf,
    /// `true` when `latest_version > current_version`.
    pub(super) update_available: bool,
}

/// Outcome of a completed self-update installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UpdateOutcome {
    /// Previous version string before replacement.
    pub(super) previous_version: String,
    /// Newly installed version string.
    pub(super) new_version: String,
    /// Release tag installed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) new_tag: String,
    /// Path of the replaced executable.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) install_path: PathBuf,
}

/// Progress snapshot emitted while downloading the release archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DownloadProgress {
    /// Archive bytes downloaded so far.
    pub(super) downloaded_bytes: u64,
    /// Total archive size from `Content-Length`, if reported.
    pub(super) total_bytes: Option<u64>,
}

/// Why a self-update check or installation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub(super) enum SelfUpdateError {
    /// This build has no prebuilt archive in the official release matrix.
    #[error(
        "no prebuilt release exists for this platform; supported targets are macOS (arm64, x86_64), Linux (x86_64, aarch64), and Windows (x86_64). Build from source with: cargo build --workspace --locked --release"
    )]
    UnsupportedPlatform,
    /// Could not determine the running executable's path.
    #[error("cannot locate the current tars executable: {0}")]
    ExecutablePath(#[source] std::io::Error),
    /// The executable path or its parent directory is not writable or looks externally managed.
    #[error("cannot update {path}: {reason}")]
    NotWritable {
        /// Resolved destination path.
        path: PathBuf,
        /// Human-readable reason / upgrade guidance.
        reason: String,
    },
    /// The release URL is not an allowed HTTPS GitHub location.
    #[error("release URL is not an allowed HTTPS GitHub location")]
    Url,
    /// Could not initialize the HTTPS client.
    #[error("could not prepare the HTTPS client: {0}")]
    Client(#[source] BoxedTransportError),
    /// The configured proxy environment variable is invalid.
    #[error("invalid proxy configuration: {0}")]
    Proxy(#[source] BoxedTransportError),
    /// Network or TLS communication failed.
    #[error("release server request failed: {0}")]
    Network(#[source] BoxedTransportError),
    /// Release server returned a non-success HTTP status.
    #[error("release server returned HTTP status {0}")]
    Status(u16),
    /// Response body or decompressed binary exceeded safety bounds.
    #[error("downloaded release data exceeds safety size limits")]
    TooLarge,
    /// Redirect resolution did not reach a `/releases/tag/<tag>` URL.
    #[error("failed to resolve latest release tag: {0}")]
    LatestResolveFailed(String),
    /// Resolved tag is not a valid `v<semver>` tag.
    #[error("release tag `{0}` is not a valid semantic version")]
    InvalidTag(String),
    /// Compiled package version could not be parsed.
    #[error("current version `{0}` is not a valid semantic version")]
    InvalidCurrentVersion(String),
    /// `SHA256SUMS.txt` was malformed or did not contain a unique entry for the archive.
    #[error("SHA256SUMS.txt validation failed: {0}")]
    ChecksumsInvalid(String),
    /// Downloaded archive SHA-256 did not match `SHA256SUMS.txt`.
    #[error("downloaded archive SHA-256 does not match SHA256SUMS.txt")]
    HashMismatch,
    /// Local filesystem operation failed.
    #[error("local file operation failed: {0}")]
    Io(#[source] std::io::Error),
    /// Release archive could not be parsed as `.tar.gz` or `.zip`.
    #[error("release archive could not be decoded: {0}")]
    Archive(#[source] std::io::Error),
    /// Archive contains an absolute or parent-relative traversal path.
    #[error("release archive contains a path that escapes the extraction directory")]
    ArchivePath,
    /// Archive contains a symbolic or hard link entry.
    #[error("release archive contains a link entry")]
    ArchiveLink,
    /// Archive contains an unsupported entry type.
    #[error("release archive contains an unsupported entry type")]
    ArchiveType,
    /// Archive does not contain `{stem}/tars`.
    #[error("release archive does not contain the tars executable")]
    ArchiveMissingBinary,
    /// Archive contains multiple matching `tars` binaries.
    #[error("release archive contains more than one tars executable")]
    ArchiveDuplicate,
    /// Downloaded binary failed `--version` preflight check before replacement.
    #[error("downloaded binary failed verification check (--version): {0}")]
    Preflight(String),
}

/// Trust anchors and runtime overrides for self-update requests.
///
/// Production builds use `ReleaseSource::production()`, pinning `github.com` and
/// `.githubusercontent.com`. Tests construct a local source pointing at an
/// ephemeral `rcgen`/`tokio-rustls` HTTPS fixture.
#[derive(Clone, Debug)]
struct ReleaseSource {
    base_url: String,
    current_version: String,
    target_override: Option<&'static str>,
    install_path_override: Option<PathBuf>,
    allowed_hosts: Vec<String>,
    extra_roots: Vec<Vec<u8>>,
    proxy: ReleaseProxyConfig,
}

impl ReleaseSource {
    fn production() -> Self {
        Self {
            base_url: DEFAULT_RELEASE_BASE_URL.to_owned(),
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            target_override: None,
            install_path_override: None,
            allowed_hosts: default_github_release_hosts(),
            extra_roots: Vec::new(),
            proxy: ReleaseProxyConfig::from_process(),
        }
    }

    fn client_config(&self) -> ReleaseClientConfig {
        ReleaseClientConfig {
            allowed_hosts: self.allowed_hosts.clone(),
            extra_roots: self.extra_roots.clone(),
            proxy: self.proxy.clone(),
        }
    }
}

/// Return the official release target triple for the compiled host platform,
/// matching `.github/workflows/release.yml`, `install.sh`, and `install.ps1`.
pub(super) fn release_target() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("x86_64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("x86_64-pc-windows-msvc")
    } else {
        None
    }
}

/// Return the release archive extension for a target triple.
fn archive_ext_for_target(target: &str) -> &'static str {
    if target.ends_with("-windows-msvc") {
        "zip"
    } else {
        "tar.gz"
    }
}

/// Check `{DEFAULT_RELEASE_BASE_URL}/releases/latest` and determine whether a newer
/// TARS release is available for this platform.
pub(super) async fn check_for_update() -> Result<UpdateCheck, SelfUpdateError> {
    check_for_update_with(&ReleaseSource::production()).await
}

/// Verify that the destination binary directory is writable before prompting or
/// downloading the release archive.
pub(super) fn verify_install_target_writable(install_path: &Path) -> Result<(), SelfUpdateError> {
    let parent = install_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| SelfUpdateError::NotWritable {
            path: install_path.to_path_buf(),
            reason: "executable path has no parent directory".to_owned(),
        })?;
    if looks_like_homebrew_cellar(install_path) {
        return Err(SelfUpdateError::NotWritable {
            path: install_path.to_path_buf(),
            reason: "executable appears to be managed by Homebrew; run `brew upgrade tars` instead"
                .to_owned(),
        });
    }
    let probe = tempfile::Builder::new()
        .prefix(".tars-write-check-")
        .tempfile_in(parent)
        .map_err(|error| SelfUpdateError::NotWritable {
            path: install_path.to_path_buf(),
            reason: format!("directory {} is not writable ({error})", parent.display()),
        })?;
    drop(probe);
    Ok(())
}

/// Download, SHA-256-verify, safely extract, preflight-check (`--version`), and
/// atomically install the update described by `check`, reporting download progress.
pub(super) async fn apply_update_with_progress(
    check: &UpdateCheck,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<UpdateOutcome, SelfUpdateError> {
    apply_update_with(check, &ReleaseSource::production(), on_progress).await
}

async fn check_for_update_with(source: &ReleaseSource) -> Result<UpdateCheck, SelfUpdateError> {
    let target = source
        .target_override
        .or_else(release_target)
        .ok_or(SelfUpdateError::UnsupportedPlatform)?;
    let install_path = match &source.install_path_override {
        Some(path) => resolve_symlink_if_needed(path.clone()),
        None => resolve_current_exe()?,
    };
    let current_semver = SemVer::parse(&source.current_version)
        .ok_or_else(|| SelfUpdateError::InvalidCurrentVersion(source.current_version.clone()))?;

    let latest_tag = resolve_latest_tag(source).await?;
    let latest_version = latest_tag
        .strip_prefix('v')
        .ok_or_else(|| SelfUpdateError::InvalidTag(latest_tag.clone()))?
        .to_owned();
    let latest_semver = SemVer::parse(&latest_version)
        .ok_or_else(|| SelfUpdateError::InvalidTag(latest_tag.clone()))?;

    Ok(UpdateCheck {
        current_version: source.current_version.clone(),
        latest_tag,
        latest_version,
        target,
        install_path,
        update_available: latest_semver > current_semver,
    })
}

async fn apply_update_with(
    check: &UpdateCheck,
    source: &ReleaseSource,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<UpdateOutcome, SelfUpdateError> {
    verify_install_target_writable(&check.install_path)?;

    let directory = check
        .install_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| SelfUpdateError::NotWritable {
            path: check.install_path.clone(),
            reason: "executable path has no parent directory".to_owned(),
        })?;

    let client = ReleaseHttpClient::build(&source.client_config()).map_err(map_transfer_error)?;

    let base_url = source.base_url.trim_end_matches('/');
    let stem = format!("tars-{}-{}", check.latest_tag, check.target);
    let archive_ext = archive_ext_for_target(check.target);
    let archive_name = format!("{stem}.{archive_ext}");
    let sums_url_raw = format!(
        "{base_url}/releases/download/{}/SHA256SUMS.txt",
        check.latest_tag
    );
    let archive_url_raw = format!(
        "{base_url}/releases/download/{}/{archive_name}",
        check.latest_tag
    );

    let sums_bytes = client
        .download_bytes(&sums_url_raw, MAX_CHECKSUMS_BYTES)
        .await
        .map_err(map_transfer_error)?;
    let expected_sha256 = parse_checksums_entry(&sums_bytes, &archive_name)?;

    let archive = client
        .stream_verified_archive(
            &archive_url_raw,
            directory,
            ".tars-download-",
            MAX_RELEASE_ARCHIVE_BYTES,
            &expected_sha256,
            |downloaded_bytes, total_bytes| {
                on_progress(DownloadProgress {
                    downloaded_bytes,
                    total_bytes,
                });
            },
        )
        .await
        .map_err(map_transfer_error)?;

    let expected_entry = PathBuf::from(&stem).join(TARS_BINARY);
    let matches_entry = |entry_path: &Path| {
        let normalized = entry_path.strip_prefix(".").unwrap_or(entry_path);
        normalized == expected_entry
    };
    let binary = if archive_ext == "zip" {
        extract_release_binary_zip(
            archive.path(),
            directory,
            ".tars-update-",
            MAX_EXTRACTED_BINARY_BYTES,
            matches_entry,
        )
    } else {
        extract_release_binary(
            archive.path(),
            directory,
            ".tars-update-",
            MAX_EXTRACTED_BINARY_BYTES,
            matches_entry,
        )
    }
    .map_err(map_extract_error)?;
    drop(archive);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(binary.path(), std::fs::Permissions::from_mode(0o755))
            .map_err(SelfUpdateError::Io)?;
    }
    binary.as_file().sync_all().map_err(SelfUpdateError::Io)?;

    // Convert into `TempPath` so the writable file descriptor is closed before
    // executing `--version` (preventing Linux `ETXTBSY`) while keeping auto-drop cleanup.
    let temp_path = binary.into_temp_path();
    verify_binary_version(&temp_path, &check.latest_version)?;

    #[cfg(windows)]
    {
        // Clean up stale backup binaries left by previous Windows self-updates
        // (a running `.exe` cannot be deleted until the updating process exits).
        if let Ok(entries) = std::fs::read_dir(directory) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(".tars-old-") && name.ends_with(".exe") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        // Windows forbids overwriting a running executable in place, but allows
        // renaming it out of the way before moving the verified replacement in.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let backup_path = directory.join(format!(".tars-old-{}-{nonce}.exe", std::process::id()));
        let moved_old = if check.install_path.exists() {
            std::fs::rename(&check.install_path, &backup_path).map_err(SelfUpdateError::Io)?;
            true
        } else {
            false
        };
        if let Err(error) = temp_path.persist(&check.install_path) {
            if moved_old {
                let _ = std::fs::rename(&backup_path, &check.install_path);
            }
            return Err(SelfUpdateError::Io(error.error));
        }
        if moved_old {
            let _ = std::fs::remove_file(&backup_path);
        }
    }
    #[cfg(not(windows))]
    temp_path
        .persist(&check.install_path)
        .map_err(|error| SelfUpdateError::Io(error.error))?;
    tars_config::fs_atomic::sync_parent_dir(directory);

    Ok(UpdateOutcome {
        previous_version: check.current_version.clone(),
        new_version: check.latest_version.clone(),
        new_tag: check.latest_tag.clone(),
        install_path: check.install_path.clone(),
    })
}

async fn resolve_latest_tag(source: &ReleaseSource) -> Result<String, SelfUpdateError> {
    let base_url = source.base_url.trim_end_matches('/');
    let start_url_raw = format!("{base_url}/releases/latest");
    let resolved_path =
        resolve_release_redirect_path(&start_url_raw, &source.client_config(), "/releases/tag/")
            .await
            .map_err(map_transfer_error)?;

    if let Some(tag) = extract_tag_from_path(&resolved_path)? {
        return Ok(tag);
    }

    Err(SelfUpdateError::LatestResolveFailed(format!(
        "final URL `{resolved_path}` did not point to a `/releases/tag/<tag>` release page"
    )))
}

fn extract_tag_from_path(path: &str) -> Result<Option<String>, SelfUpdateError> {
    let Some(pos) = path.find("/releases/tag/") else {
        return Ok(None);
    };
    let rest = &path[pos + "/releases/tag/".len()..];
    let tag = rest.split('/').next().unwrap_or("");
    if !is_valid_release_tag(tag) {
        return Err(SelfUpdateError::InvalidTag(tag.to_owned()));
    }
    Ok(Some(tag.to_owned()))
}

fn is_valid_release_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && SemVer::parse(rest).is_some()
}

/// Parse `SHA256SUMS.txt` matching `install.sh`'s strict single-entry contract.
pub(super) fn parse_checksums_entry(
    contents: &[u8],
    archive_name: &str,
) -> Result<String, SelfUpdateError> {
    let text = std::str::from_utf8(contents)
        .map_err(|_| SelfUpdateError::ChecksumsInvalid("file is not valid UTF-8".to_owned()))?;
    let mut matched: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let Some(ws_idx) = line.find([' ', '\t']) else {
            continue;
        };
        let hash_part = &line[..ws_idx];
        let filename_part = line[ws_idx..].trim_start_matches([' ', '\t']);
        if filename_part != archive_name {
            continue;
        }
        if hash_part.len() != 64 || !hash_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(SelfUpdateError::ChecksumsInvalid(format!(
                "malformed SHA-256 digest for {archive_name}"
            )));
        }
        if matched.is_some() {
            return Err(SelfUpdateError::ChecksumsInvalid(format!(
                "multiple entries found for {archive_name}"
            )));
        }
        matched = Some(hash_part.to_ascii_lowercase());
    }
    matched.ok_or_else(|| {
        SelfUpdateError::ChecksumsInvalid(format!("no entry found for {archive_name}"))
    })
}

fn verify_binary_version(
    binary_path: &Path,
    expected_version: &str,
) -> Result<(), SelfUpdateError> {
    let output = retry_executable_busy(|| {
        std::process::Command::new(binary_path)
            .arg("--version")
            .env_clear()
            .output()
    })
    .map_err(|error| {
        SelfUpdateError::Preflight(format!("could not execute binary: {}", error.kind()))
    })?;

    if !output.status.success() {
        return Err(SelfUpdateError::Preflight(match output.status.code() {
            Some(code) => format!("exited with status {code}"),
            None => "terminated by signal".to_owned(),
        }));
    }

    let expected = format!("tars {expected_version}");
    let stdout = std::str::from_utf8(&output.stdout)
        .map_err(|_| SelfUpdateError::Preflight("non-UTF-8 --version output".to_owned()))?;
    let actual = stdout.trim();
    if actual != expected {
        return Err(SelfUpdateError::Preflight(format!(
            "unexpected --version output `{actual}` (expected `{expected}`)"
        )));
    }
    Ok(())
}

fn resolve_current_exe() -> Result<PathBuf, SelfUpdateError> {
    let exe = std::env::current_exe().map_err(SelfUpdateError::ExecutablePath)?;
    Ok(resolve_symlink_if_needed(exe))
}

fn resolve_symlink_if_needed(path: PathBuf) -> PathBuf {
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(&path).unwrap_or(path),
        _ => path,
    }
}

fn looks_like_homebrew_cellar(path: &Path) -> bool {
    path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|part| part == "Cellar")
    })
}

fn map_transfer_error(error: ReleaseTransferError) -> SelfUpdateError {
    match error {
        ReleaseTransferError::Url => SelfUpdateError::Url,
        ReleaseTransferError::Client(error) => SelfUpdateError::Client(error),
        ReleaseTransferError::Proxy(error) => SelfUpdateError::Proxy(error),
        ReleaseTransferError::Network(error) => SelfUpdateError::Network(error),
        ReleaseTransferError::Status(status) => SelfUpdateError::Status(status),
        ReleaseTransferError::TooLarge => SelfUpdateError::TooLarge,
        ReleaseTransferError::HashMismatch => SelfUpdateError::HashMismatch,
        ReleaseTransferError::Redirect(reason) => SelfUpdateError::LatestResolveFailed(reason),
        ReleaseTransferError::Io(error) => SelfUpdateError::Io(error),
    }
}

fn map_extract_error(error: ReleaseExtractError) -> SelfUpdateError {
    match error {
        ReleaseExtractError::Io(error) => SelfUpdateError::Io(error),
        ReleaseExtractError::Archive(error) => SelfUpdateError::Archive(error),
        ReleaseExtractError::Path => SelfUpdateError::ArchivePath,
        ReleaseExtractError::Link => SelfUpdateError::ArchiveLink,
        ReleaseExtractError::EntryType => SelfUpdateError::ArchiveType,
        ReleaseExtractError::MissingBinary => SelfUpdateError::ArchiveMissingBinary,
        ReleaseExtractError::DuplicateBinary => SelfUpdateError::ArchiveDuplicate,
        ReleaseExtractError::TooLarge => SelfUpdateError::TooLarge,
    }
}

/// Pure SemVer 2.0.0 representation for release comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreId {
    Numeric(u64),
    Alpha(String),
}

impl SemVer {
    pub(super) fn parse(input: &str) -> Option<Self> {
        let without_build = match input.split_once('+') {
            Some((before, build)) => {
                if build.is_empty()
                    || !build
                        .split('.')
                        .all(|part| !part.is_empty() && part.bytes().all(is_semver_ident_char))
                {
                    return None;
                }
                before
            }
            None => input,
        };

        let (core, pre_str) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };

        let mut core_parts = core.split('.');
        let major = parse_numeric_no_leading_zero(core_parts.next()?)?;
        let minor = parse_numeric_no_leading_zero(core_parts.next()?)?;
        let patch = parse_numeric_no_leading_zero(core_parts.next()?)?;
        if core_parts.next().is_some() {
            return None;
        }

        let mut pre = Vec::new();
        if let Some(pre_str) = pre_str {
            if pre_str.is_empty() {
                return None;
            }
            for segment in pre_str.split('.') {
                if segment.is_empty() || !segment.bytes().all(is_semver_ident_char) {
                    return None;
                }
                if segment.bytes().all(|b| b.is_ascii_digit()) {
                    pre.push(PreId::Numeric(parse_numeric_no_leading_zero(segment)?));
                } else {
                    pre.push(PreId::Alpha(segment.to_owned()));
                }
            }
        }

        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn is_semver_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

fn parse_numeric_no_leading_zero(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return None;
    }
    raw.parse().ok()
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            },
            non_eq => non_eq,
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
#[path = "../../../../../infra/tools/src/download_support/test_fixture.rs"]
mod https_fixture;
#[cfg(test)]
mod tests;
