//! Ring 2 HTTPS release transport, SHA-256 streaming verification, and bounded
//! single-binary `.tar.gz`/`.zip` extraction helpers without exposing `reqwest` types.

use crate::download_support::{
    ClientConfig, ExtractError, MAX_REDIRECTS, ProxyConfig, TransferError, allowed_github_hosts,
    build_client, download_bytes, extract_single_binary, extract_single_binary_zip, hex_digest,
    host_allowed, parse_allowed_https_url, run_with_etxtbsy_retry, stream_verified_archive,
};
use std::path::Path;

/// Opaque boxed transport error keeping `reqwest` isolated inside Ring 2.
pub type BoxedTransportError = Box<dyn std::error::Error + Send + Sync>;

/// Process proxy configuration read from environment variables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseProxyConfig {
    /// Proxy URL from `$HTTPS_PROXY` / `$https_proxy` / `$ALL_PROXY` / `$all_proxy`.
    pub proxy: Option<String>,
    /// `$NO_PROXY` / `$no_proxy` bypass list.
    pub no_proxy: Option<String>,
}

impl ReleaseProxyConfig {
    /// Read proxy variables once from the process environment.
    pub fn from_process() -> Self {
        let inner = ProxyConfig::from_process();
        Self {
            proxy: inner.proxy,
            no_proxy: inner.no_proxy,
        }
    }

    fn to_inner(&self) -> ProxyConfig {
        ProxyConfig {
            proxy: self.proxy.clone(),
            no_proxy: self.no_proxy.clone(),
        }
    }
}

/// Configuration used to construct an allowlist-enforced HTTPS release client.
#[derive(Clone, Debug)]
pub struct ReleaseClientConfig {
    /// Exact hostnames or `.suffix` domain allowlist entries.
    pub allowed_hosts: Vec<String>,
    /// Optional additional PEM-encoded root CA certificates (used by local TLS fixtures).
    pub extra_roots: Vec<Vec<u8>>,
    /// Explicit proxy configuration.
    pub proxy: ReleaseProxyConfig,
}

/// Transport/download error returned by Ring 2 release download helpers.
#[derive(Debug)]
pub enum ReleaseTransferError {
    /// Initial or redirected URL is not an allowed HTTPS host.
    Url,
    /// HTTPS client initialization failed.
    Client(BoxedTransportError),
    /// Proxy configuration was rejected.
    Proxy(BoxedTransportError),
    /// Network or TLS communication failed.
    Network(BoxedTransportError),
    /// Server returned a non-success HTTP status code.
    Status(u16),
    /// Response body exceeded configured byte ceiling.
    TooLarge,
    /// Streamed archive SHA-256 did not match expected digest.
    HashMismatch,
    /// Redirect chain failed (`Location` missing or redirect limit exceeded).
    Redirect(String),
    /// Local temporary file I/O failed.
    Io(std::io::Error),
}

impl From<TransferError> for ReleaseTransferError {
    fn from(error: TransferError) -> Self {
        match error {
            TransferError::Url => Self::Url,
            TransferError::Client(err) => Self::Client(Box::new(err)),
            TransferError::Proxy(err) => Self::Proxy(Box::new(err)),
            TransferError::Network(err) => Self::Network(Box::new(err)),
            TransferError::Status(code) => Self::Status(code),
            TransferError::TooLarge => Self::TooLarge,
            TransferError::HashMismatch => Self::HashMismatch,
            TransferError::Io(err) => Self::Io(err),
        }
    }
}

/// Archive validation and single-binary extraction error.
#[derive(Debug)]
pub enum ReleaseExtractError {
    /// Local filesystem I/O failed while opening or writing extracted bytes.
    Io(std::io::Error),
    /// `.tar.gz` or `.zip` stream decoding failed.
    Archive(std::io::Error),
    /// Archive entry contained empty, absolute, or parent-relative (`..`) path components.
    Path,
    /// Archive contained a symbolic or hard link entry.
    Link,
    /// Archive contained an entry that was neither a regular file nor a directory.
    EntryType,
    /// Archive did not contain the expected binary entry.
    MissingBinary,
    /// Archive contained multiple matching binary entries.
    DuplicateBinary,
    /// Decompressed binary exceeded configured byte ceiling.
    TooLarge,
}

impl From<ExtractError> for ReleaseExtractError {
    fn from(error: ExtractError) -> Self {
        match error {
            ExtractError::Io(err) => Self::Io(err),
            ExtractError::Archive(err) => Self::Archive(err),
            ExtractError::Path => Self::Path,
            ExtractError::Link => Self::Link,
            ExtractError::EntryType => Self::EntryType,
            ExtractError::MissingBinary => Self::MissingBinary,
            ExtractError::DuplicateBinary => Self::DuplicateBinary,
            ExtractError::TooLarge => Self::TooLarge,
        }
    }
}

/// Default GitHub release host allowlist (`github.com` and `.githubusercontent.com`).
pub fn default_github_release_hosts() -> Vec<String> {
    allowed_github_hosts()
}

/// Render raw digest bytes as lowercase hexadecimal.
pub fn format_hex_digest(bytes: &[u8]) -> String {
    hex_digest(bytes)
}

/// Retry transient `ETXTBSY` (`ExecutableFileBusy`) errors when executing a freshly written binary.
pub fn retry_executable_busy<T, F>(op: F) -> std::io::Result<T>
where
    F: FnMut() -> std::io::Result<T>,
{
    run_with_etxtbsy_retry(op)
}

/// Extract the single binary matching `matches_entry` from a `.tar.gz` archive into `directory`.
pub fn extract_release_binary(
    archive_path: &Path,
    directory: &Path,
    temp_prefix: &str,
    max_extracted_bytes: u64,
    matches_entry: impl Fn(&Path) -> bool,
) -> Result<tempfile::NamedTempFile, ReleaseExtractError> {
    extract_single_binary(
        archive_path,
        directory,
        temp_prefix,
        max_extracted_bytes,
        matches_entry,
    )
    .map_err(ReleaseExtractError::from)
}

/// Extract the single binary matching `matches_entry` from a `.zip` archive into `directory`.
pub fn extract_release_binary_zip(
    archive_path: &Path,
    directory: &Path,
    temp_prefix: &str,
    max_extracted_bytes: u64,
    matches_entry: impl Fn(&Path) -> bool,
) -> Result<tempfile::NamedTempFile, ReleaseExtractError> {
    extract_single_binary_zip(
        archive_path,
        directory,
        temp_prefix,
        max_extracted_bytes,
        matches_entry,
    )
    .map_err(ReleaseExtractError::from)
}

/// Allowlist-enforced HTTPS client for release metadata and archive downloads.
pub struct ReleaseHttpClient {
    inner: reqwest::Client,
    allowed_hosts: Vec<String>,
}

impl ReleaseHttpClient {
    /// Construct an HTTPS-only client with redirect allowlist, timeouts, proxy, and root CAs.
    pub fn build(config: &ReleaseClientConfig) -> Result<Self, ReleaseTransferError> {
        let inner = build_client(&ClientConfig {
            allowed_hosts: config.allowed_hosts.clone(),
            extra_roots: config.extra_roots.clone(),
            proxy: config.proxy.to_inner(),
            follow_redirects: true,
        })?;
        Ok(Self {
            inner,
            allowed_hosts: config.allowed_hosts.clone(),
        })
    }

    /// Download a small HTTPS resource into memory, bounded by `max_bytes`.
    pub async fn download_bytes(
        &self,
        raw_url: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ReleaseTransferError> {
        let url = parse_allowed_https_url(raw_url, &self.allowed_hosts)?;
        download_bytes(&self.inner, url, max_bytes)
            .await
            .map_err(ReleaseTransferError::from)
    }

    /// Stream an HTTPS archive into a temporary file in `directory` while verifying its size and SHA-256.
    pub async fn stream_verified_archive(
        &self,
        raw_url: &str,
        directory: &Path,
        temp_prefix: &str,
        max_bytes: u64,
        expected_sha256_lower: &str,
        on_progress: impl FnMut(u64, Option<u64>),
    ) -> Result<tempfile::NamedTempFile, ReleaseTransferError> {
        let url = parse_allowed_https_url(raw_url, &self.allowed_hosts)?;
        stream_verified_archive(
            &self.inner,
            url,
            directory,
            temp_prefix,
            max_bytes,
            expected_sha256_lower,
            on_progress,
        )
        .await
        .map_err(ReleaseTransferError::from)
    }
}

/// Walk HTTPS redirects from `start_url_raw` (`HEAD` with `405`/`501` fallback to `GET`),
/// enforcing `config.allowed_hosts` on every hop, and return the resolved URL path once a
/// redirect target path contains `stop_path_substring` or a `2xx` final URL is reached.
pub async fn resolve_release_redirect_path(
    start_url_raw: &str,
    config: &ReleaseClientConfig,
    stop_path_substring: &str,
) -> Result<String, ReleaseTransferError> {
    let mut current_url = parse_allowed_https_url(start_url_raw, &config.allowed_hosts)?;
    let client = build_client(&ClientConfig {
        allowed_hosts: config.allowed_hosts.clone(),
        extra_roots: config.extra_roots.clone(),
        proxy: config.proxy.to_inner(),
        follow_redirects: false,
    })?;

    let mut use_get = false;
    for _ in 0..=MAX_REDIRECTS {
        let response = if use_get {
            client.get(current_url.clone()).send().await
        } else {
            client.head(current_url.clone()).send().await
        }
        .map_err(|err| ReleaseTransferError::Network(Box::new(err)))?;

        let status = response.status();
        if !use_get && matches!(status.as_u16(), 405 | 501) {
            use_get = true;
            continue;
        }

        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|val| val.to_str().ok())
                .ok_or_else(|| {
                    ReleaseTransferError::Redirect(
                        "redirect response missing Location header".to_owned(),
                    )
                })?;
            let next_url = current_url
                .join(location)
                .map_err(|_| ReleaseTransferError::Url)?;
            let Some(host) = next_url.host_str() else {
                return Err(ReleaseTransferError::Url);
            };
            if next_url.scheme() != "https" || !host_allowed(host, &config.allowed_hosts) {
                return Err(ReleaseTransferError::Url);
            }
            if next_url.path().contains(stop_path_substring) {
                return Ok(next_url.path().to_owned());
            }
            current_url = next_url;
            continue;
        }

        if !status.is_success() {
            return Err(ReleaseTransferError::Status(status.as_u16()));
        }

        return Ok(current_url.path().to_owned());
    }

    Err(ReleaseTransferError::Redirect(
        "too many redirects resolving latest release".to_owned(),
    ))
}
