//! Runtime version, environment overrides (`TARS_HOME`, `TARS_CONFIG`), and binary lookup checks.

use super::types::{DoctorInput, DoctorItem, DoctorStatus, push_item};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn check_runtime(input: &DoctorInput<'_>, items: &mut Vec<DoctorItem>) {
    push_item(
        items,
        "runtime",
        "TARS",
        DoctorStatus::Ok,
        format!(
            "version {} ({}/{})",
            input.version,
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        None,
    );

    if let Some(val) = std::env::var_os("TARS_HOME") {
        let path = PathBuf::from(&val);
        if val.is_empty() {
            push_item(
                items,
                "runtime",
                "Env TARS_HOME",
                DoctorStatus::Warn,
                "set to empty value (ignored; falling back to default)",
                Some("unset TARS_HOME or set it to an absolute directory path".into()),
            );
        } else if !path.is_absolute() {
            push_item(
                items,
                "runtime",
                "Env TARS_HOME",
                DoctorStatus::Warn,
                "set to a relative path (ignored; falling back to default)",
                Some("set TARS_HOME to an absolute directory path".into()),
            );
        } else {
            push_item(
                items,
                "runtime",
                "Env TARS_HOME",
                DoctorStatus::Ok,
                format!("absolute path ({})", path.display()),
                None,
            );
        }
    }

    if let Some(val) = std::env::var_os("TARS_CONFIG") {
        let path = PathBuf::from(&val);
        if val.is_empty() {
            push_item(
                items,
                "runtime",
                "Env TARS_CONFIG",
                DoctorStatus::Warn,
                "set to empty value",
                Some("unset TARS_CONFIG or point it to a valid config.toml".into()),
            );
        } else if input.config_disabled {
            push_item(
                items,
                "runtime",
                "Env TARS_CONFIG",
                DoctorStatus::Warn,
                "set, but ignored because --no-config is active",
                None,
            );
        } else if !path.is_absolute() {
            push_item(
                items,
                "runtime",
                "Env TARS_CONFIG",
                DoctorStatus::Warn,
                "set to a relative path (resolved against current working directory)",
                Some("prefer an absolute path for TARS_CONFIG".into()),
            );
        } else {
            push_item(
                items,
                "runtime",
                "Env TARS_CONFIG",
                DoctorStatus::Ok,
                format!("absolute path ({})", path.display()),
                None,
            );
        }
    }
}

pub(crate) fn command_exists_without_spawning(command: &str, path_env: Option<&OsStr>) -> bool {
    let cmd_path = Path::new(command);
    if cmd_path.is_absolute() || command.contains('/') || command.contains('\\') {
        return is_executable_file(cmd_path);
    }
    let Some(path_var) = path_env else {
        return false;
    };
    std::env::split_paths(path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| {
            let candidate = dir.join(command);
            if is_executable_file(&candidate) {
                return true;
            }
            #[cfg(windows)]
            if cmd_path.extension().is_none()
                && is_executable_file(&dir.join(format!("{command}.exe")))
            {
                return true;
            }
            false
        })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
