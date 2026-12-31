//! Deterministic tests for `tars update` engine against an ephemeral local HTTPS fixture.

use super::https_fixture::{Entry, Fixture, Handler, Reply, start, tar_gz};
use super::*;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tars_tools::release_download::format_hex_digest;

const TEST_TARGET: &str = "test-target";

fn sha256_hex(bytes: &[u8]) -> String {
    format_hex_digest(&Sha256::digest(bytes))
}

fn source_for(fixture: &Fixture, install_path: PathBuf) -> ReleaseSource {
    ReleaseSource {
        base_url: format!("https://{}", fixture.address),
        current_version: "0.3.0".to_owned(),
        target_override: Some(TEST_TARGET),
        install_path_override: Some(install_path),
        allowed_hosts: vec!["127.0.0.1".to_owned()],
        extra_roots: vec![fixture.ca_pem.clone()],
        proxy: ReleaseProxyConfig::default(),
    }
}

fn release_bundle(tag: &str, binary_bytes: &[u8]) -> (String, Vec<u8>, Vec<u8>) {
    let stem = format!("tars-{tag}-{TEST_TARGET}");
    let archive_name = format!("{stem}.tar.gz");
    let archive_entry = format!("{stem}/{TARS_BINARY}");
    let license_entry = format!("{stem}/LICENSE");
    let archive = tar_gz(&[
        Entry::Dir(&format!("{stem}/")),
        Entry::File(&license_entry, b"MIT"),
        Entry::File(&archive_entry, binary_bytes),
    ]);
    let sums = format!("{}  {}\n", sha256_hex(&archive), archive_name).into_bytes();
    (archive_name, archive, sums)
}

fn dir_entry_count(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn semver_parsing_and_ordering_follow_semver_2_rules() {
    let v030 = SemVer::parse("0.3.0").unwrap();
    let v040_rc1 = SemVer::parse("0.4.0-rc.1").unwrap();
    let v040_rc2 = SemVer::parse("0.4.0-rc.2").unwrap();
    let v040_rc10 = SemVer::parse("0.4.0-rc.10").unwrap();
    let v040_alpha = SemVer::parse("0.4.0-1").unwrap();
    let v040_beta = SemVer::parse("0.4.0-alpha").unwrap();
    let v040 = SemVer::parse("0.4.0").unwrap();
    let v040_build = SemVer::parse("0.4.0+20261208").unwrap();

    assert!(v030 < v040_rc1);
    assert!(v040_rc1 < v040_rc2);
    assert!(v040_rc2 < v040_rc10);
    assert!(v040_rc10 < v040);
    assert!(v040_alpha < v040_beta);
    assert_eq!(v040, v040_build);

    for invalid in [
        "",
        "0.3",
        "0.3.0.1",
        "01.0.0",
        "0.3.0-",
        "0.3.0+",
        "0.3.0-01",
        "0.3.0-a..b",
        "v0.3.0",
    ] {
        assert!(
            SemVer::parse(invalid).is_none(),
            "should reject {invalid:?}"
        );
    }
}

#[test]
fn release_target_matches_supported_host_platforms() {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert_eq!(release_target(), Some("aarch64-apple-darwin"));
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        assert_eq!(release_target(), Some("x86_64-apple-darwin"));
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        assert_eq!(release_target(), Some("x86_64-unknown-linux-gnu"));
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        assert_eq!(release_target(), Some("aarch64-unknown-linux-gnu"));
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        assert_eq!(release_target(), Some("x86_64-pc-windows-msvc"));
    } else {
        assert_eq!(release_target(), None);
    }
    assert_eq!(archive_ext_for_target("x86_64-pc-windows-msvc"), "zip");
    assert_eq!(archive_ext_for_target("aarch64-apple-darwin"), "tar.gz");
    assert_eq!(archive_ext_for_target("x86_64-unknown-linux-gnu"), "tar.gz");
}

#[test]
fn checksums_parser_matches_exact_archive_and_rejects_malformed_input() {
    let valid_hash = "A".repeat(64);
    let other_hash = "b".repeat(64);
    let body = format!(
        "\r\n{other_hash}\t tars-v0.4.0-other.tar.gz\r\n{valid_hash}  tars-v0.4.0-aarch64-apple-darwin.tar.gz\r\n"
    );
    let parsed =
        parse_checksums_entry(body.as_bytes(), "tars-v0.4.0-aarch64-apple-darwin.tar.gz").unwrap();
    assert_eq!(parsed, "a".repeat(64));

    assert!(matches!(
        parse_checksums_entry(body.as_bytes(), "tars-v0.4.0-missing.tar.gz"),
        Err(SelfUpdateError::ChecksumsInvalid(msg)) if msg.contains("no entry")
    ));

    let duplicate = format!(
        "{other_hash}  tars-v0.4.0-target.tar.gz\n{other_hash}  tars-v0.4.0-target.tar.gz\n"
    );
    assert!(matches!(
        parse_checksums_entry(duplicate.as_bytes(), "tars-v0.4.0-target.tar.gz"),
        Err(SelfUpdateError::ChecksumsInvalid(msg)) if msg.contains("multiple entries")
    ));

    let bad_len = "abcd  tars-v0.4.0-target.tar.gz\n";
    assert!(matches!(
        parse_checksums_entry(bad_len.as_bytes(), "tars-v0.4.0-target.tar.gz"),
        Err(SelfUpdateError::ChecksumsInvalid(msg)) if msg.contains("malformed")
    ));
}

#[tokio::test]
async fn check_resolves_latest_redirect_and_compares_versions() {
    let handler: Handler = Arc::new(|request, address| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply::redirect(format!("https://{address}/releases/tag/v0.4.0"))
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    std::fs::write(&bin, b"old").unwrap();

    let mut source = source_for(&fixture, bin);
    let check = check_for_update_with(&source).await.unwrap();
    assert_eq!(check.current_version, "0.3.0");
    assert_eq!(check.latest_tag, "v0.4.0");
    assert_eq!(check.latest_version, "0.4.0");
    assert!(check.update_available);
    assert_eq!(fixture.requests(), 1);

    source.current_version = "0.4.0".to_owned();
    let same = check_for_update_with(&source).await.unwrap();
    assert!(!same.update_available);

    source.current_version = "0.5.0".to_owned();
    let newer = check_for_update_with(&source).await.unwrap();
    assert!(!newer.update_available);
}

#[tokio::test]
async fn check_falls_back_to_get_when_head_returns_405() {
    let handler: Handler = Arc::new(|request, _| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply {
                status: "405 Method Not Allowed",
                headers: Vec::new(),
                content_length: Some(0),
                body: Vec::new(),
            }
        } else if request.starts_with("GET /releases/latest ") {
            Reply::redirect("/releases/tag/v0.4.1".to_owned())
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    std::fs::write(&bin, b"old").unwrap();

    let check = check_for_update_with(&source_for(&fixture, bin))
        .await
        .unwrap();
    assert_eq!(check.latest_tag, "v0.4.1");
    assert!(check.update_available);
    assert_eq!(fixture.requests(), 2);
}

#[tokio::test]
async fn check_rejects_disallowed_redirect_and_non_https_urls() {
    let handler: Handler = Arc::new(|request, _| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply::redirect("https://evil.example/releases/tag/v9.9.9".to_owned())
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    std::fs::write(&bin, b"old").unwrap();

    let err = check_for_update_with(&source_for(&fixture, bin.clone()))
        .await
        .unwrap_err();
    assert!(matches!(err, SelfUpdateError::Url), "{err:?}");
    assert_eq!(fixture.requests(), 1);

    let mut non_https = source_for(&fixture, bin);
    non_https.base_url = format!("http://{}", fixture.address);
    let err = check_for_update_with(&non_https).await.unwrap_err();
    assert!(matches!(err, SelfUpdateError::Url), "{err:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn apply_update_replaces_binary_atomically_with_sha256_and_preflight() {
    use std::os::unix::fs::PermissionsExt;

    let script = b"#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"tars 0.4.0\"\n  exit 0\nfi\nexit 1\n";
    let (archive_name, archive, sums) = release_bundle("v0.4.0", script);

    let expected_archive_len = u64::try_from(archive.len()).unwrap();
    let archive_path = format!("/releases/download/v0.4.0/{archive_name}");
    let handler: Handler = Arc::new(move |request, address| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply::redirect(format!("https://{address}/releases/tag/v0.4.0"))
        } else if request.starts_with("GET /releases/download/v0.4.0/SHA256SUMS.txt ") {
            Reply::ok(sums.clone())
        } else if request.starts_with(&format!("GET {archive_path} ")) {
            Reply::redirect(format!("https://{address}/cdn/{archive_name}"))
        } else if request.starts_with(&format!("GET /cdn/{archive_name} ")) {
            Reply::ok(archive.clone())
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    std::fs::write(&bin, b"#!/bin/sh\necho \"tars 0.3.0\"\n").unwrap();

    let source = source_for(&fixture, bin.clone());
    let check = check_for_update_with(&source).await.unwrap();
    assert!(check.update_available);

    let mut progress_events = Vec::new();
    let outcome = apply_update_with(&check, &source, |p| progress_events.push(p))
        .await
        .unwrap();
    assert!(!progress_events.is_empty());
    assert_eq!(progress_events.first().unwrap().downloaded_bytes, 0);
    assert_eq!(
        progress_events.last().unwrap(),
        &DownloadProgress {
            downloaded_bytes: expected_archive_len,
            total_bytes: Some(expected_archive_len),
        }
    );
    assert!(
        progress_events
            .windows(2)
            .all(|w| w[0].downloaded_bytes <= w[1].downloaded_bytes)
    );
    assert_eq!(outcome.previous_version, "0.3.0");
    assert_eq!(outcome.new_version, "0.4.0");
    assert_eq!(outcome.new_tag, "v0.4.0");
    assert_eq!(outcome.install_path, bin);

    let mode = std::fs::metadata(&bin).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert_eq!(std::fs::read(&bin).unwrap(), script);
    assert_eq!(
        dir_entry_count(dir.path()),
        1,
        "no temporary files left behind"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn apply_update_follows_symlinked_executable_to_real_target() {
    let script = b"#!/bin/sh\necho \"tars 0.4.0\"\n";
    let (archive_name, archive, sums) = release_bundle("v0.4.0", script);
    let archive_path = format!("/releases/download/v0.4.0/{archive_name}");
    let handler: Handler = Arc::new(move |request, address| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply::redirect(format!("https://{address}/releases/tag/v0.4.0"))
        } else if request.starts_with("GET /releases/download/v0.4.0/SHA256SUMS.txt ") {
            Reply::ok(sums.clone())
        } else if request.starts_with(&format!("GET {archive_path} ")) {
            Reply::ok(archive.clone())
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let real_bin = dir.path().join("tars-real");
    let link_bin = dir.path().join("tars");
    std::fs::write(&real_bin, b"old-binary").unwrap();
    std::os::unix::fs::symlink(&real_bin, &link_bin).unwrap();

    let source = source_for(&fixture, link_bin.clone());
    let check = check_for_update_with(&source).await.unwrap();
    let outcome = apply_update_with(&check, &source, |_| {}).await.unwrap();

    assert_eq!(
        outcome.install_path,
        std::fs::canonicalize(&real_bin).unwrap()
    );
    assert_eq!(std::fs::read(&real_bin).unwrap(), script);
    assert!(
        std::fs::symlink_metadata(&link_bin)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[tokio::test]
async fn apply_update_fails_closed_on_checksum_mismatch_and_preserves_original_binary() {
    let script = b"#!/bin/sh\necho \"tars 0.4.0\"\n";
    let (archive_name, archive, _) = release_bundle("v0.4.0", script);
    let bad_sums = format!("{}  {}\n", "0".repeat(64), archive_name).into_bytes();
    let archive_path = format!("/releases/download/v0.4.0/{archive_name}");
    let handler: Handler = Arc::new(move |request, address| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply::redirect(format!("https://{address}/releases/tag/v0.4.0"))
        } else if request.starts_with("GET /releases/download/v0.4.0/SHA256SUMS.txt ") {
            Reply::ok(bad_sums.clone())
        } else if request.starts_with(&format!("GET {archive_path} ")) {
            Reply::ok(archive.clone())
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    std::fs::write(&bin, b"original-tars-binary").unwrap();

    let source = source_for(&fixture, bin.clone());
    let check = check_for_update_with(&source).await.unwrap();
    let err = apply_update_with(&check, &source, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, SelfUpdateError::HashMismatch), "{err:?}");
    assert_eq!(std::fs::read(&bin).unwrap(), b"original-tars-binary");
    assert_eq!(dir_entry_count(dir.path()), 1);
}

#[tokio::test]
async fn apply_update_rejects_disallowed_archive_redirect_and_preserves_original() {
    let (_, _, sums) = release_bundle("v0.4.0", b"unused");
    let archive_name = format!("tars-v0.4.0-{TEST_TARGET}.tar.gz");
    let archive_path = format!("/releases/download/v0.4.0/{archive_name}");
    let handler: Handler = Arc::new(move |request, address| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply::redirect(format!("https://{address}/releases/tag/v0.4.0"))
        } else if request.starts_with("GET /releases/download/v0.4.0/SHA256SUMS.txt ") {
            Reply::ok(sums.clone())
        } else if request.starts_with(&format!("GET {archive_path} ")) {
            Reply::redirect("https://untrusted.invalid/tars.tar.gz".to_owned())
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    std::fs::write(&bin, b"original").unwrap();

    let source = source_for(&fixture, bin.clone());
    let check = check_for_update_with(&source).await.unwrap();
    let err = apply_update_with(&check, &source, |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, SelfUpdateError::Network(_)), "{err:?}");
    assert_eq!(std::fs::read(&bin).unwrap(), b"original");
    assert_eq!(dir_entry_count(dir.path()), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn apply_update_rejects_unsafe_archives_and_bad_preflight_versions() {
    let stem = format!("tars-v0.4.0-{TEST_TARGET}");
    let archive_name = format!("{stem}.tar.gz");
    let archive_entry = format!("{stem}/{TARS_BINARY}");

    type ArchiveCase = (Vec<u8>, fn(&SelfUpdateError) -> bool, &'static str);
    let cases: Vec<ArchiveCase> = vec![
        (
            tar_gz(&[
                Entry::File(&format!("{stem}/../escape"), b"bad"),
                Entry::File(&archive_entry, b"#!/bin/sh\necho \"tars 0.4.0\"\n"),
            ]),
            |e| matches!(e, SelfUpdateError::ArchivePath),
            "parent traversal",
        ),
        (
            tar_gz(&[
                Entry::File("/tmp/escape", b"bad"),
                Entry::File(&archive_entry, b"#!/bin/sh\necho \"tars 0.4.0\"\n"),
            ]),
            |e| matches!(e, SelfUpdateError::ArchivePath),
            "absolute path",
        ),
        (
            tar_gz(&[
                Entry::File(&archive_entry, b"#!/bin/sh\necho \"tars 0.4.0\"\n"),
                Entry::Symlink(&format!("{stem}/link"), "/etc/passwd"),
            ]),
            |e| matches!(e, SelfUpdateError::ArchiveLink),
            "symlink",
        ),
        (
            tar_gz(&[
                Entry::File(&archive_entry, b"#!/bin/sh\necho \"tars 0.4.0\"\n"),
                Entry::HardLink(&format!("{stem}/hard"), "tars"),
            ]),
            |e| matches!(e, SelfUpdateError::ArchiveLink),
            "hardlink",
        ),
        (
            tar_gz(&[Entry::File(
                "wrong-stem/tars",
                b"#!/bin/sh\necho \"tars 0.4.0\"\n",
            )]),
            |e| matches!(e, SelfUpdateError::ArchiveMissingBinary),
            "missing expected stem binary",
        ),
        (
            tar_gz(&[Entry::File(
                &archive_entry,
                b"#!/bin/sh\necho \"tars 0.3.0\"\n",
            )]),
            |e| matches!(e, SelfUpdateError::Preflight(msg) if msg.contains("unexpected --version")),
            "wrong version preflight",
        ),
        (
            tar_gz(&[Entry::File(&archive_entry, b"#!/bin/sh\nexit 9\n")]),
            |e| matches!(e, SelfUpdateError::Preflight(msg) if msg.contains("status 9")),
            "failing preflight exit status",
        ),
    ];

    for (archive, check_err, label) in cases {
        let sums = format!("{}  {}\n", sha256_hex(&archive), archive_name).into_bytes();
        let archive_path = format!("/releases/download/v0.4.0/{archive_name}");
        let handler: Handler = Arc::new(move |request, address| {
            if request.starts_with("HEAD /releases/latest ") {
                Reply::redirect(format!("https://{address}/releases/tag/v0.4.0"))
            } else if request.starts_with("GET /releases/download/v0.4.0/SHA256SUMS.txt ") {
                Reply::ok(sums.clone())
            } else if request.starts_with(&format!("GET {archive_path} ")) {
                Reply::ok(archive.clone())
            } else {
                Reply::not_found()
            }
        });
        let fixture = start(handler).await;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("tars");
        std::fs::write(&bin, b"original-tars").unwrap();

        let source = source_for(&fixture, bin.clone());
        let check = check_for_update_with(&source).await.unwrap();
        let err = apply_update_with(&check, &source, |_| {})
            .await
            .unwrap_err();
        assert!(check_err(&err), "{label}: unexpected error {err:?}");
        assert_eq!(std::fs::read(&bin).unwrap(), b"original-tars", "{label}");
        assert_eq!(dir_entry_count(dir.path()), 1, "{label}");
    }
}

#[test]
fn verify_install_target_writable_rejects_homebrew_and_readonly_dirs() {
    let cellar = PathBuf::from("/opt/homebrew/Cellar/tars/0.3.0/bin/tars");
    let err = verify_install_target_writable(&cellar).unwrap_err();
    assert!(
        matches!(err, SelfUpdateError::NotWritable { ref reason, .. } if reason.contains("brew upgrade tars")),
        "{err:?}"
    );

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    verify_install_target_writable(&bin).unwrap();
    assert_eq!(dir_entry_count(dir.path()), 0);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !rustix::process::geteuid().is_root() {
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
            let err = verify_install_target_writable(&bin).unwrap_err();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                matches!(err, SelfUpdateError::NotWritable { .. }),
                "{err:?}"
            );
        }
    }
}

#[cfg(unix)]
fn zip_store(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let offset = u32::try_from(out.len()).unwrap();
        let crc = crc32(data);
        let size = u32::try_from(data.len()).unwrap();
        let name_len = u16::try_from(name_bytes.len()).unwrap();

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // STORE
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len()).unwrap();
    let cd_size = u32::try_from(central.len()).unwrap();
    let count = u16::try_from(entries.len()).unwrap();
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(unix)]
#[tokio::test]
async fn apply_update_supports_windows_zip_archive_path() {
    const WIN_TARGET: &str = "x86_64-pc-windows-msvc";
    let script = b"#!/bin/sh\necho \"tars 0.4.0\"\n";
    let stem = format!("tars-v0.4.0-{WIN_TARGET}");
    let archive_name = format!("{stem}.zip");
    let archive_entry = format!("{stem}/{TARS_BINARY}");
    let license_entry = format!("{stem}/LICENSE");
    let archive = zip_store(&[(&license_entry, b"MIT"), (&archive_entry, script)]);
    let sums = format!("{}  {}\n", sha256_hex(&archive), archive_name).into_bytes();

    let archive_path = format!("/releases/download/v0.4.0/{archive_name}");
    let handler: Handler = Arc::new(move |request, address| {
        if request.starts_with("HEAD /releases/latest ") {
            Reply::redirect(format!("https://{address}/releases/tag/v0.4.0"))
        } else if request.starts_with("GET /releases/download/v0.4.0/SHA256SUMS.txt ") {
            Reply::ok(sums.clone())
        } else if request.starts_with(&format!("GET {archive_path} ")) {
            Reply::ok(archive.clone())
        } else {
            Reply::not_found()
        }
    });
    let fixture = start(handler).await;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tars");
    std::fs::write(&bin, b"old").unwrap();

    let mut source = source_for(&fixture, bin.clone());
    source.target_override = Some(WIN_TARGET);
    let check = check_for_update_with(&source).await.unwrap();
    let outcome = apply_update_with(&check, &source, |_| {}).await.unwrap();

    assert_eq!(outcome.new_version, "0.4.0");
    assert_eq!(std::fs::read(&bin).unwrap(), script);
    assert_eq!(dir_entry_count(dir.path()), 1);
}
