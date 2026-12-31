//! Consent-gated download and installation of the managed ripgrep.
//!
//! Every network operation in TARS's external tool support lives here, and it
//! only runs after a caller has obtained the user's consent. The rules are
//! enforced in one place: HTTPS only, an allowlist of `github.com` and GitHub's
//! release asset hosts applied to the initial URL and every redirect, a size
//! cap and an overall timeout, proxy environment variables, a SHA-256 check
//! against the embedded value, extraction of only the single `rg` entry,
//! mode 0755 and an atomic rename into place.

use super::manifest::RipgrepAsset;
use super::status::{ToolEnvironment, ToolSource, ToolStatus, probe_version};
use crate::download_support::{
    self, ClientConfig, ExtractError, ProxyConfig, TransferError, allowed_github_hosts,
    build_client, parse_allowed_https_url, sha256_file, stream_verified_archive,
};
#[cfg(test)]
use crate::download_support::{hex_digest, host_allowed};
use std::ffi::OsStr;
use std::path::Path;
use tars_config::Config;

/// Largest archive accepted from the release server.
const MAX_ARCHIVE_BYTES: u64 = 10 * 1024 * 1024;

/// Largest single file accepted from the archive after decompression. The
/// pinned `rg` executable is a few MiB; the bound keeps a decompression bomb
/// from filling the disk even if the pinned archive were ever replaced.
const MAX_EXTRACTED_BYTES: u64 = 32 * 1024 * 1024;

/// Why a managed download or installation did not complete.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DownloadError {
    /// The archive URL is not an allowed HTTPS GitHub release location.
    #[error("download URL is not an allowed HTTPS GitHub release location")]
    Url,
    /// An injected root certificate or client option is invalid.
    #[error("could not prepare the HTTPS client: {0}")]
    Client(#[source] reqwest::Error),
    /// The configured proxy environment variable is not a valid proxy URL.
    #[error("invalid proxy configuration: {0}")]
    Proxy(#[source] reqwest::Error),
    /// The release server could not be reached or the transfer failed.
    #[error("download failed: {0}")]
    Network(#[source] reqwest::Error),
    /// The release server answered with an unsuccessful status.
    #[error("release server returned HTTP status {0}")]
    Status(u16),
    /// The body exceeds the accepted size.
    #[error("download exceeds the 10 MiB limit")]
    TooLarge,
    /// The archive bytes do not match the pinned SHA-256.
    #[error("archive SHA-256 does not match the pinned value")]
    HashMismatch,
    /// The extracted executable does not match its own pinned SHA-256.
    #[error("extracted rg SHA-256 does not match the pinned value")]
    BinaryHashMismatch,
    /// A local file operation failed.
    #[error("local file operation failed: {0}")]
    Io(#[source] std::io::Error),
    /// The archive could not be decoded as gzip or tar.
    #[error("archive could not be decoded: {0}")]
    Archive(#[source] std::io::Error),
    /// The archive contains an absolute or parent-relative path.
    #[error("archive contains a path that escapes the extraction directory")]
    ArchivePath,
    /// The archive contains a symbolic or hard link.
    #[error("archive contains a link entry")]
    ArchiveLink,
    /// The archive contains an entry that is neither a file nor a directory.
    #[error("archive contains an unsupported entry type")]
    ArchiveType,
    /// The archive does not contain the expected executable.
    #[error("archive does not contain the rg executable")]
    ArchiveMissingRg,
    /// The archive contains more than one `rg` executable.
    #[error("archive contains more than one rg executable")]
    ArchiveDuplicate,
    /// The installed executable did not report its version.
    #[error("installed rg could not be verified: {0}")]
    Version(String),
    /// The destination does not name a file inside a directory.
    #[error("managed tool destination is not a file path")]
    Destination,
}

/// Why a consent-gated managed installation was refused or failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InstallError {
    /// The configured source is not the managed copy; nothing was downloaded.
    #[error("rg is configured as {0}; managed installation does not apply")]
    NotManaged(String),
    /// This build has no pinned archive for the host platform.
    #[error("no managed ripgrep release exists for this platform")]
    UnsupportedPlatform,
    /// The user TARS directory cannot be determined.
    #[error("cannot locate the user TARS directory; set TARS_HOME or HOME")]
    NoDataDirectory,
    /// The download or local installation failed.
    #[error(transparent)]
    Download(#[from] DownloadError),
}

/// The trust inputs for one download.
///
/// Production builds this from the embedded manifest and the process
/// environment. Unit tests inject a local HTTPS fixture's URL, hash, allowed
/// host and trusted root instead; those values never come from configuration
/// or the network.
#[derive(Clone, Debug)]
struct DownloadSource {
    url: String,
    sha256: String,
    binary_sha256: String,
    allowed_hosts: Vec<String>,
    extra_roots: Vec<Vec<u8>>,
    proxy: Option<String>,
    no_proxy: Option<String>,
}

impl DownloadSource {
    fn from_asset(asset: &RipgrepAsset, environment: &ToolEnvironment) -> Self {
        Self {
            url: asset.url.to_owned(),
            sha256: asset.sha256.to_owned(),
            binary_sha256: asset.binary_sha256.to_owned(),
            allowed_hosts: allowed_github_hosts(),
            extra_roots: Vec::new(),
            proxy: environment.proxy.clone(),
            no_proxy: environment.no_proxy.clone(),
        }
    }
}

/// Download and install the managed ripgrep.
///
/// The caller must obtain explicit user consent first: this performs network
/// access. The embedded manifest supplies the URL, SHA-256 and allowed hosts;
/// the process environment supplies the user TARS directory and proxy settings.
/// Every failure leaves nothing at the final path.
pub async fn install_managed_rg(config: &Config) -> Result<ToolStatus, InstallError> {
    install_managed_rg_with(config, &ToolEnvironment::from_process()).await
}

/// Install against an explicit environment; see [`install_managed_rg`].
///
/// The configured source must be `auto` or `managed`; otherwise nothing is
/// downloaded and [`InstallError::NotManaged`] is returned.
pub async fn install_managed_rg_with(
    config: &Config,
    environment: &ToolEnvironment,
) -> Result<ToolStatus, InstallError> {
    if !matches!(
        config.ripgrep_source(),
        ToolSource::Auto | ToolSource::Managed
    ) {
        return Err(InstallError::NotManaged(
            config.ripgrep_source().to_string(),
        ));
    }
    let asset = super::manifest::ripgrep_asset().ok_or(InstallError::UnsupportedPlatform)?;
    let source = DownloadSource::from_asset(asset, environment);
    install_managed_rg_with_source(config, environment, asset, &source).await
}

async fn install_managed_rg_with_source(
    config: &Config,
    environment: &ToolEnvironment,
    asset: &RipgrepAsset,
    source: &DownloadSource,
) -> Result<ToolStatus, InstallError> {
    if !matches!(
        config.ripgrep_source(),
        ToolSource::Auto | ToolSource::Managed
    ) {
        return Err(InstallError::NotManaged(
            config.ripgrep_source().to_string(),
        ));
    }
    let destination = super::status::managed_path(environment, asset.target)
        .ok_or(InstallError::NoDataDirectory)?;
    let version = install(source, &destination).await?;
    Ok(ToolStatus::ready(
        config.ripgrep_source().clone(),
        Some(destination),
        Some(version),
    ))
}

/// Run one download and installation into `destination`.
///
/// This is the whole consent-gated operation and is only reachable from the
/// public installation functions and from tests.
async fn install(source: &DownloadSource, destination: &Path) -> Result<String, DownloadError> {
    let url =
        parse_allowed_https_url(&source.url, &source.allowed_hosts).map_err(map_transfer_error)?;
    let directory = destination.parent().ok_or(DownloadError::Destination)?;
    std::fs::create_dir_all(directory).map_err(DownloadError::Io)?;
    let client = build_client(&ClientConfig {
        allowed_hosts: source.allowed_hosts.clone(),
        extra_roots: source.extra_roots.clone(),
        proxy: ProxyConfig {
            proxy: source.proxy.clone(),
            no_proxy: source.no_proxy.clone(),
        },
        follow_redirects: true,
    })
    .map_err(map_transfer_error)?;

    let is_zip = url.path().ends_with(".zip");
    let archive = stream_verified_archive(
        &client,
        url,
        directory,
        ".rg-download-",
        MAX_ARCHIVE_BYTES,
        &source.sha256,
        |_, _| {},
    )
    .await
    .map_err(map_transfer_error)?;

    let matches_rg = |path: &Path| path.file_name() == Some(OsStr::new(super::status::RG_BINARY));
    let binary = if is_zip {
        download_support::extract_single_binary_zip(
            archive.path(),
            directory,
            ".rg-install-",
            MAX_EXTRACTED_BYTES,
            matches_rg,
        )
    } else {
        download_support::extract_single_binary(
            archive.path(),
            directory,
            ".rg-install-",
            MAX_EXTRACTED_BYTES,
            matches_rg,
        )
    }
    .map_err(map_extract_error)?;
    let extracted = sha256_file(binary.path()).map_err(DownloadError::Io)?;
    if extracted != source.binary_sha256 {
        return Err(DownloadError::BinaryHashMismatch);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(binary.path(), std::fs::Permissions::from_mode(0o755))
            .map_err(DownloadError::Io)?;
    }
    binary.as_file().sync_all().map_err(DownloadError::Io)?;
    binary
        .persist(destination)
        .map_err(|error| DownloadError::Io(error.error))?;
    tars_config::fs_atomic::sync_parent_dir(directory);
    match probe_version(destination) {
        Ok(version) => Ok(version),
        Err(reason) => {
            let _ = std::fs::remove_file(destination);
            Err(DownloadError::Version(reason))
        }
    }
}

fn map_transfer_error(error: TransferError) -> DownloadError {
    match error {
        TransferError::Url => DownloadError::Url,
        TransferError::Client(error) => DownloadError::Client(error),
        TransferError::Proxy(error) => DownloadError::Proxy(error),
        TransferError::Network(error) => DownloadError::Network(error),
        TransferError::Status(status) => DownloadError::Status(status),
        TransferError::TooLarge => DownloadError::TooLarge,
        TransferError::HashMismatch => DownloadError::HashMismatch,
        TransferError::Io(error) => DownloadError::Io(error),
    }
}

fn map_extract_error(error: ExtractError) -> DownloadError {
    match error {
        ExtractError::Io(error) => DownloadError::Io(error),
        ExtractError::Archive(error) => DownloadError::Archive(error),
        ExtractError::Path => DownloadError::ArchivePath,
        ExtractError::Link => DownloadError::ArchiveLink,
        ExtractError::EntryType => DownloadError::ArchiveType,
        ExtractError::MissingBinary => DownloadError::ArchiveMissingRg,
        ExtractError::DuplicateBinary => DownloadError::ArchiveDuplicate,
        ExtractError::TooLarge => DownloadError::TooLarge,
    }
}

#[cfg(test)]
mod tests;
