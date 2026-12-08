//! Shared HTTPS transport, SHA-256 verification, and bounded tar extraction
//! primitives for consent-gated binary downloads (`external_tools` and `self_update`).

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Component, Path};
use std::time::Duration;
use tar::Archive;

/// Connection timeout for HTTPS release requests.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Overall deadline for one HTTP request/download.
pub(crate) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum redirect hops accepted for one release request.
pub(crate) const MAX_REDIRECTS: usize = 8;

/// Hosts a managed GitHub release download may contact.
///
/// Entries are exact host names unless they start with a dot, which matches
/// that suffix and every subdomain: release downloads redirect from
/// `github.com` to a `*.githubusercontent.com` asset host.
pub(crate) const ALLOWED_HOST_PATTERNS: &[&str] = &["github.com", ".githubusercontent.com"];

pub(crate) const ETXTBSY_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(5),
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
];

/// Default host allowlist used in production release downloads.
pub(crate) fn allowed_github_hosts() -> Vec<String> {
    ALLOWED_HOST_PATTERNS
        .iter()
        .map(|pattern| (*pattern).to_owned())
        .collect()
}

/// Process proxy configuration read from environment variables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProxyConfig {
    /// Proxy URL from `$HTTPS_PROXY` / `$https_proxy` / `$ALL_PROXY` / `$all_proxy`.
    pub(crate) proxy: Option<String>,
    /// `$NO_PROXY` / `$no_proxy` bypass list.
    pub(crate) no_proxy: Option<String>,
}

impl ProxyConfig {
    /// Read proxy variables once from the process environment.
    pub(crate) fn from_process() -> Self {
        let proxy = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok())
            .filter(|value| !value.is_empty());
        let no_proxy = ["NO_PROXY", "no_proxy"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok())
            .filter(|value| !value.is_empty());
        Self { proxy, no_proxy }
    }
}

/// Configuration used to construct an allowlist-enforced HTTPS client.
#[derive(Clone, Debug)]
pub(crate) struct ClientConfig {
    pub(crate) allowed_hosts: Vec<String>,
    pub(crate) extra_roots: Vec<Vec<u8>>,
    pub(crate) proxy: ProxyConfig,
    pub(crate) follow_redirects: bool,
}

/// Transport/download error returned by shared download helpers.
#[derive(Debug)]
pub(crate) enum TransferError {
    Url,
    Client(reqwest::Error),
    Proxy(reqwest::Error),
    Network(reqwest::Error),
    Status(u16),
    TooLarge,
    HashMismatch,
    Io(std::io::Error),
}

/// Archive validation and extraction error.
#[derive(Debug)]
pub(crate) enum ExtractError {
    Io(std::io::Error),
    Archive(std::io::Error),
    Path,
    Link,
    EntryType,
    MissingBinary,
    DuplicateBinary,
    TooLarge,
}

/// Parse `raw` as an HTTPS URL whose host matches `allowed_hosts`.
pub(crate) fn parse_allowed_https_url(
    raw: &str,
    allowed_hosts: &[String],
) -> Result<reqwest::Url, TransferError> {
    let url = reqwest::Url::parse(raw).map_err(|_| TransferError::Url)?;
    let Some(host) = url.host_str() else {
        return Err(TransferError::Url);
    };
    if url.scheme() != "https" || !host_allowed(host, allowed_hosts) {
        return Err(TransferError::Url);
    }
    Ok(url)
}

/// Check a host against exact or `.suffix` allowlist entries (case-insensitive).
pub(crate) fn host_allowed(host: &str, allowed_hosts: &[String]) -> bool {
    let host_lower = host.to_ascii_lowercase();
    allowed_hosts.iter().any(|pattern| {
        let pattern_lower = pattern.to_ascii_lowercase();
        match pattern_lower.strip_prefix('.') {
            Some(suffix) => host_lower == suffix || host_lower.ends_with(pattern_lower.as_str()),
            None => host_lower == pattern_lower,
        }
    })
}

/// Build an HTTPS-only `reqwest::Client` with redirect allowlist, timeouts, proxy, and roots.
pub(crate) fn build_client(config: &ClientConfig) -> Result<reqwest::Client, TransferError> {
    let redirect = if config.follow_redirects {
        redirect_policy(config.allowed_hosts.clone())
    } else {
        reqwest::redirect::Policy::none()
    };
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(redirect)
        .user_agent(concat!("tars/", env!("CARGO_PKG_VERSION")));
    if let Some(proxy) = &config.proxy.proxy {
        let mut proxy = reqwest::Proxy::all(proxy).map_err(TransferError::Proxy)?;
        if let Some(no_proxy) = &config.proxy.no_proxy {
            proxy = proxy.no_proxy(reqwest::NoProxy::from_string(no_proxy));
        }
        builder = builder.proxy(proxy);
    }
    for root in &config.extra_roots {
        builder = builder.add_root_certificate(
            reqwest::Certificate::from_pem(root).map_err(TransferError::Client)?,
        );
    }
    builder.build().map_err(TransferError::Client)
}

pub(crate) fn redirect_policy(allowed_hosts: Vec<String>) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        match attempt.url().host_str() {
            Some(host) if host_allowed(host, &allowed_hosts) => attempt.follow(),
            _ => attempt.error("redirect target is not an allowed GitHub release host"),
        }
    })
}

/// Stream an HTTP response body into memory, bounded by `max_bytes`.
pub(crate) async fn download_bytes(
    client: &reqwest::Client,
    url: reqwest::Url,
    max_bytes: u64,
) -> Result<Vec<u8>, TransferError> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(TransferError::Network)?;
    if !response.status().is_success() {
        return Err(TransferError::Status(response.status().as_u16()));
    }
    if let Some(length) = response.content_length()
        && length > max_bytes
    {
        return Err(TransferError::TooLarge);
    }
    let mut bytes = Vec::new();
    let mut written: u64 = 0;
    while let Some(chunk) = response.chunk().await.map_err(TransferError::Network)? {
        written = written.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if written > max_bytes {
            return Err(TransferError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Stream an HTTPS archive into a temporary file in `directory` while checking its size and SHA-256.
pub(crate) async fn stream_verified_archive(
    client: &reqwest::Client,
    url: reqwest::Url,
    directory: &Path,
    temp_prefix: &str,
    max_bytes: u64,
    expected_sha256_lower: &str,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<tempfile::NamedTempFile, TransferError> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(TransferError::Network)?;
    if !response.status().is_success() {
        return Err(TransferError::Status(response.status().as_u16()));
    }
    let total_bytes = response.content_length();
    if let Some(length) = total_bytes
        && length > max_bytes
    {
        return Err(TransferError::TooLarge);
    }

    let mut archive = tempfile::Builder::new()
        .prefix(temp_prefix)
        .tempfile_in(directory)
        .map_err(TransferError::Io)?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    on_progress(0, total_bytes);
    while let Some(chunk) = response.chunk().await.map_err(TransferError::Network)? {
        written = written.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if written > max_bytes {
            return Err(TransferError::TooLarge);
        }
        hasher.update(&chunk);
        std::io::Write::write_all(&mut archive, &chunk).map_err(TransferError::Io)?;
        on_progress(written, total_bytes);
    }
    std::io::Write::flush(&mut archive).map_err(TransferError::Io)?;
    archive.as_file().sync_all().map_err(TransferError::Io)?;
    let actual = hex_digest(&hasher.finalize());
    if actual != expected_sha256_lower {
        return Err(TransferError::HashMismatch);
    }
    Ok(archive)
}

/// Render raw digest bytes as lowercase hexadecimal.
pub(crate) fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut output, byte| {
        let _ = write!(output, "{byte:02x}");
        output
    })
}

/// Hash a file for SHA-256 verification checks.
pub(crate) fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_digest(&hasher.finalize()))
}

/// Validate every path in an archive against empty, absolute, or parent-relative traversal.
pub(crate) fn validate_entry_path(path: &Path) -> Result<(), ExtractError> {
    if path.as_os_str().is_empty() {
        return Err(ExtractError::Path);
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ExtractError::Path);
            }
        }
    }
    Ok(())
}

/// Extract the single binary matching `matches_entry` from a `.tar.gz` archive
/// into a temporary file inside `directory`.
///
/// Rejects links, path traversal, special entry types, missing or duplicate matches,
/// and extracted sizes exceeding `max_extracted_bytes`.
pub(crate) fn extract_single_binary(
    archive_path: &Path,
    directory: &Path,
    temp_prefix: &str,
    max_extracted_bytes: u64,
    matches_entry: impl Fn(&Path) -> bool,
) -> Result<tempfile::NamedTempFile, ExtractError> {
    let file = std::fs::File::open(archive_path).map_err(ExtractError::Io)?;
    let mut archive = Archive::new(GzDecoder::new(file));
    let mut binary: Option<tempfile::NamedTempFile> = None;
    for entry in archive.entries().map_err(ExtractError::Archive)? {
        let mut entry = entry.map_err(ExtractError::Archive)?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(ExtractError::Link);
        }
        if !entry_type.is_file() && !entry_type.is_dir() {
            return Err(ExtractError::EntryType);
        }
        let path = entry.path().map_err(ExtractError::Archive)?;
        validate_entry_path(&path)?;
        if entry_type.is_dir() || !matches_entry(&path) {
            continue;
        }
        if binary.is_some() {
            return Err(ExtractError::DuplicateBinary);
        }
        let size = entry.header().size().map_err(ExtractError::Archive)?;
        if size > max_extracted_bytes {
            return Err(ExtractError::TooLarge);
        }
        let mut file = tempfile::Builder::new()
            .prefix(temp_prefix)
            .tempfile_in(directory)
            .map_err(ExtractError::Io)?;
        let mut limited = (&mut entry).take(max_extracted_bytes + 1);
        let copied = std::io::copy(&mut limited, &mut file).map_err(ExtractError::Io)?;
        if copied > max_extracted_bytes {
            return Err(ExtractError::TooLarge);
        }
        binary = Some(file);
    }
    binary.ok_or(ExtractError::MissingBinary)
}

/// Retry transient `ETXTBSY` (`ExecutableFileBusy`) errors when executing a
/// freshly written binary in a multi-threaded process.
pub(crate) fn run_with_etxtbsy_retry<T, F>(mut op: F) -> std::io::Result<T>
where
    F: FnMut() -> std::io::Result<T>,
{
    for delay in ETXTBSY_RETRY_DELAYS {
        match op() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(delay);
            }
            result => return result,
        }
    }
    op()
}

#[cfg(test)]
pub(crate) mod test_fixture;
