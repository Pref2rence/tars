//! Pure-Rust policy translation and command-line helpers for the Windows MXC backend.
//!
//! Kept free of `mxc-sdk` imports so path normalization, credential denial
//! wiring, `CommandLineToArgvW` quoting, and preflight decisions are compiled
//! and unit-tested on every platform.

use super::backend::{BackendId, BackendReport, Capability, SandboxError, SandboxUnavailable};
use super::credentials;
use super::policy::{ReadScope, SandboxPolicy};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Normalized filesystem lists passed to MXC `FilesystemPolicy`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MxcFilesystemSpec {
    pub(crate) readwrite_paths: Vec<String>,
    pub(crate) readonly_paths: Vec<String>,
    pub(crate) denied_paths: Vec<String>,
}

/// Static capability report for the Windows MXC (`ProcessContainer` / PSEC) backend.
///
/// MXC runs the process inside a Windows PSEC container attached to a Job Object
/// and tears down the job tree via `TerminateJobObject` on kill/timeout.
pub(crate) fn static_report() -> BackendReport {
    BackendReport {
        backend: BackendId::MXC,
        file_read: Capability::Full,
        file_write: Capability::Full,
        network: Capability::Full,
        signal_isolation: Capability::Full,
        descendant_lifecycle: Capability::Full,
    }
}

/// Evaluate MXC host capability flags without launching a container.
pub(crate) fn check_preflight(
    api_present: bool,
    supports_deny_paths: bool,
) -> Result<(), SandboxUnavailable> {
    if !api_present {
        return Err(SandboxUnavailable::new(
            BackendId::MXC,
            "Windows ProcessContainer is unavailable: PSEC is not enabled \
             (requires Windows 11 24H2 / Server 2025 build 26100+)",
        ));
    }
    if !supports_deny_paths {
        return Err(SandboxUnavailable::new(
            BackendId::MXC,
            "Windows ProcessContainer does not advertise native denied-path support \
             (PSEC FileSystemDeny)",
        ));
    }
    Ok(())
}

/// Convert a policy path to a plain UTF-8 Windows path string for MXC.
///
/// Rejects non-UTF-8 paths and embedded NULs. Strips verbatim prefixes
/// (`\\?\UNC\` -> `\\`, `\\?\` -> ``) so canonical paths returned by
/// `std::fs::canonicalize` match MXC's path comparisons.
pub(crate) fn normalize_mxc_path(path: &Path) -> Result<String, SandboxError> {
    let raw = path
        .to_str()
        .ok_or_else(|| SandboxError::UnrepresentablePath(path.to_path_buf()))?;
    if raw.contains('\0') {
        return Err(SandboxError::UnrepresentablePath(path.to_path_buf()));
    }
    let normalized = if let Some(rest) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.to_owned()
    };
    Ok(normalized)
}

/// Translate a platform-neutral [`SandboxPolicy`] into MXC filesystem lists.
pub(crate) fn build_filesystem_spec(
    policy: &SandboxPolicy,
    home: Option<&Path>,
    system_baseline_dirs: &[PathBuf],
    host_read_roots: &[PathBuf],
) -> Result<MxcFilesystemSpec, SandboxError> {
    let mut readwrite_paths = Vec::with_capacity(policy.write_roots.len());
    for path in &policy.write_roots {
        readwrite_paths.push(normalize_mxc_path(path)?);
    }

    let mut readonly_paths = Vec::new();
    for path in &policy.read_roots {
        readonly_paths.push(normalize_mxc_path(path)?);
    }
    if policy.system_baseline() {
        for path in system_baseline_dirs {
            readonly_paths.push(normalize_mxc_path(path)?);
        }
    }
    if policy.read_scope() == ReadScope::Host {
        for path in host_read_roots {
            readonly_paths.push(normalize_mxc_path(path)?);
        }
    }
    for path in &policy.read_only_subpaths {
        readonly_paths.push(normalize_mxc_path(path)?);
    }
    for path in &policy.protected_entries {
        readonly_paths.push(normalize_mxc_path(path)?);
    }

    let mut denied_paths = Vec::new();
    for path in &policy.denied_paths {
        denied_paths.push(normalize_mxc_path(path)?);
    }
    if policy.read_scope() == ReadScope::Host
        && let Some(home) = home
    {
        let denials = credentials::home_denials(home);
        for path in denials.directories.into_iter().chain(denials.files) {
            denied_paths.push(normalize_mxc_path(&path)?);
        }
    }

    dedup_windows_paths(&mut readwrite_paths);
    dedup_windows_paths(&mut readonly_paths);
    dedup_windows_paths(&mut denied_paths);

    Ok(MxcFilesystemSpec {
        readwrite_paths,
        readonly_paths,
        denied_paths,
    })
}

/// Deduplicate Windows paths case-insensitively while preserving first-seen order.
fn dedup_windows_paths(paths: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::with_capacity(paths.len());
    paths.retain(|path| seen.insert(path.to_ascii_lowercase()));
}

/// Environment variables Windows requires in the child block when
/// `inherit_default_environment` is `false` (checked case-insensitively by MXC).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const REQUIRED_CHILD_ENV_VARS: [&str; 2] = ["SYSTEMROOT", "LOCALAPPDATA"];

/// Verify that a caller-supplied environment block contains the variables
/// Windows process containers require when `inherit_default_environment` is `false`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn check_required_env(entries: &[(String, String)]) -> Result<(), SandboxError> {
    let missing: Vec<&str> = REQUIRED_CHILD_ENV_VARS
        .into_iter()
        .filter(|required| {
            !entries
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case(required))
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(SandboxError::InvalidLaunch(format!(
        "MXC environment is missing required Windows variable(s): {}",
        missing.join(", ")
    )))
}

/// Format a Windows process exit code, appending the unsigned hexadecimal
/// form for negative NTSTATUS values (such as `-1073741502` / `0xC0000142`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn format_exit_status(code: i32) -> String {
    if code < 0 {
        format!("{code} / 0x{:08X}", code as u32)
    } else {
        code.to_string()
    }
}

/// Convert launch environment entries into UTF-8 `(key, value)` pairs for MXC.
pub(crate) fn env_entries(
    env: &[(OsString, OsString)],
) -> Result<Vec<(String, String)>, SandboxError> {
    let mut entries = Vec::with_capacity(env.len());
    for (key, value) in env {
        let key = key.to_str().ok_or_else(|| {
            SandboxError::InvalidLaunch("environment variable name is not valid UTF-8".into())
        })?;
        let value = value.to_str().ok_or_else(|| {
            SandboxError::InvalidLaunch(format!(
                "environment variable value for {key:?} is not valid UTF-8"
            ))
        })?;
        if key.contains('\0') || value.contains('\0') {
            return Err(SandboxError::InvalidLaunch(format!(
                "environment variable {key:?} contains a NUL byte"
            )));
        }
        entries.push((key.to_owned(), value.to_owned()));
    }
    Ok(entries)
}

/// Build a Windows `CreateProcessW` command line using `CommandLineToArgvW` quoting.
pub(crate) fn format_windows_command_line(
    program: &Path,
    args: &[OsString],
) -> Result<String, SandboxError> {
    let program = normalize_mxc_path(program)?;
    let mut line = String::new();
    push_quoted_windows_arg(&mut line, &program);
    for arg in args {
        let text = arg.to_str().ok_or_else(|| {
            SandboxError::InvalidLaunch("command argument is not valid UTF-8".into())
        })?;
        if text.contains('\0') {
            return Err(SandboxError::InvalidLaunch(
                "command argument contains a NUL byte".into(),
            ));
        }
        line.push(' ');
        push_quoted_windows_arg(&mut line, text);
    }
    Ok(line)
}

fn push_quoted_windows_arg(out: &mut String, arg: &str) {
    if !arg.is_empty() && !arg.chars().any(|ch| ch == ' ' || ch == '\t' || ch == '"') {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
}

/// Collect existing Windows system and program directories for the read baseline.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn system_baseline_dirs(env_get: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for name in ["SystemRoot", "WINDIR", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(value) = env_get(name) {
            let path = PathBuf::from(value);
            if path.is_absolute() && path.is_dir() {
                dirs.push(path);
            }
        }
    }
    dirs
}

/// Collect accessible drive roots for `ReadScope::Host`, skipping unmounted drives.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn host_read_roots(
    system_drive: Option<&OsStr>,
    write_roots: &[PathBuf],
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(drive) = system_drive.and_then(OsStr::to_str) {
        let trimmed = drive.trim_end_matches(['\\', '/']);
        if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
            let root = PathBuf::from(format!(r"{trimmed}\"));
            if std::fs::read_dir(&root).is_ok() {
                roots.push(root);
            }
        }
    }
    for path in write_roots {
        if let Some(text) = path.to_str() {
            let trimmed = text.strip_prefix(r"\\?\").unwrap_or(text);
            let bytes = trimmed.as_bytes();
            if bytes.len() >= 2 && bytes[1] == b':' {
                let root = PathBuf::from(format!(r"{}:\", bytes[0] as char));
                if std::fs::read_dir(&root).is_ok() {
                    roots.push(root);
                }
            }
        }
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_requires_psec_and_native_deny_paths() {
        let no_psec = check_preflight(false, false).unwrap_err();
        assert_eq!(no_psec.backend, BackendId::MXC);
        assert!(no_psec.reason.contains("26100"), "{no_psec}");

        let no_deny = check_preflight(true, false).unwrap_err();
        assert_eq!(no_deny.backend, BackendId::MXC);
        assert!(no_deny.reason.contains("FileSystemDeny"), "{no_deny}");

        assert!(check_preflight(true, true).is_ok());
    }

    #[test]
    fn normalize_mxc_path_strips_verbatim_prefixes_and_rejects_nul() {
        assert_eq!(
            normalize_mxc_path(Path::new(r"\\?\C:\Users\dev\repo")).unwrap(),
            r"C:\Users\dev\repo"
        );
        assert_eq!(
            normalize_mxc_path(Path::new(r"\\?\UNC\server\share\repo")).unwrap(),
            r"\\server\share\repo"
        );
        assert_eq!(
            normalize_mxc_path(Path::new(r"\\?\unc\server\share\repo")).unwrap(),
            r"\\server\share\repo"
        );
        assert_eq!(
            normalize_mxc_path(Path::new(r"C:\plain\path")).unwrap(),
            r"C:\plain\path"
        );
        assert!(normalize_mxc_path(Path::new("C:\\bad\0path")).is_err());
    }

    #[test]
    fn format_windows_command_line_quotes_per_command_line_to_argv_w() {
        let args = vec![
            OsString::from("plain"),
            OsString::from("two words"),
            OsString::from(r#"say "hi""#),
            OsString::from(r"C:\trailing dir\"),
            OsString::from(""),
        ];
        let line =
            format_windows_command_line(Path::new(r"\\?\C:\Program Files\rg.exe"), &args).unwrap();
        assert_eq!(
            line,
            r#""C:\Program Files\rg.exe" plain "two words" "say \"hi\"" "C:\trailing dir\\" """#
        );
        assert!(
            format_windows_command_line(Path::new(r"C:\bin\rg.exe"), &[OsString::from("a\0b")])
                .is_err()
        );
    }

    #[test]
    fn build_filesystem_spec_separates_roots_host_and_credential_denials() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let baseline = tempfile::tempdir().unwrap();
        let secret = home.path().join(".ssh");

        let roots_policy = SandboxPolicy::new(
            [workspace.path().to_path_buf()],
            [workspace.path().to_path_buf()],
        )
        .unwrap()
        .with_read_scope(ReadScope::Roots)
        .with_denied_path(&secret)
        .unwrap();
        let roots_spec = build_filesystem_spec(
            &roots_policy,
            Some(home.path()),
            &[baseline.path().to_path_buf()],
            &[],
        )
        .unwrap();
        assert_eq!(roots_spec.readwrite_paths.len(), 1);
        assert!(
            roots_spec
                .readonly_paths
                .contains(&normalize_mxc_path(baseline.path()).unwrap())
        );
        assert_eq!(
            roots_spec.denied_paths,
            vec![
                normalize_mxc_path(&std::fs::canonicalize(home.path()).unwrap().join(".ssh"))
                    .unwrap()
            ]
        );

        let host_root = tempfile::tempdir().unwrap();
        let host_policy = SandboxPolicy::new([], [workspace.path().to_path_buf()])
            .unwrap()
            .with_read_scope(ReadScope::Host);
        let host_spec = build_filesystem_spec(
            &host_policy,
            Some(home.path()),
            &[baseline.path().to_path_buf()],
            &[host_root.path().to_path_buf()],
        )
        .unwrap();
        assert!(
            host_spec
                .readonly_paths
                .contains(&normalize_mxc_path(host_root.path()).unwrap())
        );
        assert!(
            host_spec
                .denied_paths
                .iter()
                .any(|path| path.ends_with(".ssh"))
        );
        assert!(
            host_spec
                .denied_paths
                .iter()
                .any(|path| path.ends_with(".tars/credentials.toml")
                    || path.ends_with(r".tars\credentials.toml"))
        );
    }

    #[test]
    fn dedup_windows_paths_is_case_insensitive_and_preserves_order() {
        let mut paths = vec![
            r"C:\Windows".to_owned(),
            r"c:\windows".to_owned(),
            r"C:\Program Files".to_owned(),
        ];
        dedup_windows_paths(&mut paths);
        assert_eq!(paths, vec![r"C:\Windows", r"C:\Program Files"]);
    }

    #[test]
    fn env_entries_accepts_utf8_and_rejects_nul() {
        let ok = env_entries(&[
            (
                OsString::from("PATH"),
                OsString::from(r"C:\Windows\System32"),
            ),
            (OsString::from("TEMP"), OsString::from(r"C:\Temp")),
        ])
        .unwrap();
        assert_eq!(
            ok,
            vec![
                ("PATH".to_owned(), r"C:\Windows\System32".to_owned()),
                ("TEMP".to_owned(), r"C:\Temp".to_owned()),
            ]
        );
        assert!(env_entries(&[(OsString::from("BAD\0KEY"), OsString::from("v"))]).is_err());
        assert!(env_entries(&[(OsString::from("KEY"), OsString::from("a\0b"))]).is_err());
    }

    #[test]
    fn check_required_env_matches_mxc_contract_case_insensitively() {
        let missing_both = check_required_env(&[]).unwrap_err();
        assert!(missing_both.to_string().contains("SYSTEMROOT"));
        assert!(missing_both.to_string().contains("LOCALAPPDATA"));

        let missing_local =
            check_required_env(&[("SystemRoot".to_owned(), r"C:\Windows".to_owned())]).unwrap_err();
        assert!(!missing_local.to_string().contains("SYSTEMROOT"));
        assert!(missing_local.to_string().contains("LOCALAPPDATA"));

        assert!(
            check_required_env(&[
                ("SystemRoot".to_owned(), r"C:\Windows".to_owned()),
                ("localappdata".to_owned(), r"C:\Temp".to_owned()),
            ])
            .is_ok()
        );
    }

    #[test]
    fn format_exit_status_includes_hex_for_negative_ntstatus() {
        assert_eq!(format_exit_status(0), "0");
        assert_eq!(format_exit_status(12), "12");
        assert_eq!(
            format_exit_status(-1_073_741_502),
            "-1073741502 / 0xC0000142"
        );
    }

    #[test]
    fn static_report_marks_all_dimensions_full_for_mxc() {
        let report = static_report();
        assert_eq!(report.backend, BackendId::MXC);
        assert_eq!(report.file_read, Capability::Full);
        assert_eq!(report.file_write, Capability::Full);
        assert_eq!(report.network, Capability::Full);
        assert_eq!(report.signal_isolation, Capability::Full);
        assert_eq!(report.descendant_lifecycle, Capability::Full);
    }
}
