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

const DEFAULT_WINDOWS_PATHEXT: &[&str] = &[".COM", ".EXE", ".BAT", ".CMD"];

pub(crate) fn command_exists_without_spawning(command: &str, path_env: Option<&OsStr>) -> bool {
    let pathext = std::env::var_os("PATHEXT");
    command_exists_without_spawning_impl(command, path_env, pathext.as_deref(), cfg!(windows))
}

fn parse_pathext(pathext: Option<&OsStr>) -> Vec<String> {
    let parsed: Vec<String> = pathext
        .and_then(OsStr::to_str)
        .map(|raw| {
            raw.split(';')
                .map(str::trim)
                .filter(|entry| entry.starts_with('.') && entry.len() > 1)
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default();
    if parsed.is_empty() {
        DEFAULT_WINDOWS_PATHEXT
            .iter()
            .map(|ext| ext.to_ascii_lowercase())
            .collect()
    } else {
        parsed
    }
}

fn has_windows_executable_ext(path: &Path, exts: &[String]) -> bool {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    let dot_ext = format!(".{}", ext.to_ascii_lowercase());
    exts.iter().any(|candidate| candidate == &dot_ext)
}

fn command_exists_without_spawning_impl(
    command: &str,
    path_env: Option<&OsStr>,
    pathext_env: Option<&OsStr>,
    is_windows: bool,
) -> bool {
    let win_exts = if is_windows {
        parse_pathext(pathext_env)
    } else {
        Vec::new()
    };
    let cmd_path = Path::new(command);
    if cmd_path.is_absolute() || command.contains('/') || command.contains('\\') {
        if is_windows {
            if is_executable_file_for(cmd_path, true, &win_exts) {
                return true;
            }
            if cmd_path.extension().is_none() {
                return win_exts.iter().any(|ext| {
                    is_executable_file_for(
                        &PathBuf::from(format!("{command}{ext}")),
                        true,
                        &win_exts,
                    )
                });
            }
            return false;
        }
        return is_executable_file_for(cmd_path, false, &win_exts);
    }
    let Some(path_var) = path_env else {
        return false;
    };
    std::env::split_paths(path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| {
            let candidate = dir.join(command);
            if is_executable_file_for(&candidate, is_windows, &win_exts) {
                return true;
            }
            if is_windows && cmd_path.extension().is_none() {
                return win_exts.iter().any(|ext| {
                    is_executable_file_for(&dir.join(format!("{command}{ext}")), true, &win_exts)
                });
            }
            false
        })
}

fn is_executable_file_for(path: &Path, is_windows: bool, win_exts: &[String]) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        return has_windows_executable_ext(path, win_exts);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_pathext_lookup_matches_shims_and_rejects_extensionless_files() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("rg");
        let cmd_shim = dir.path().join("npx.cmd");
        let exe_bin = dir.path().join("tool.exe");
        let upper_exe = dir.path().join("upper.EXE");
        let text_file = dir.path().join("notes.txt");
        fs::write(&plain, "not executable").unwrap();
        fs::write(&cmd_shim, "@echo off\n").unwrap();
        fs::write(&exe_bin, "binary").unwrap();
        fs::write(&upper_exe, "binary").unwrap();
        fs::write(&text_file, "hello").unwrap();

        let path_env = dir.path().as_os_str();
        let custom_ext = OsStr::new(".EXE;.CMD");

        assert!(command_exists_without_spawning_impl(
            "npx",
            Some(path_env),
            Some(custom_ext),
            true,
        ));
        assert!(command_exists_without_spawning_impl(
            "tool",
            Some(path_env),
            None,
            true,
        ));
        assert!(command_exists_without_spawning_impl(
            upper_exe.to_str().unwrap(),
            None,
            None,
            true,
        ));
        assert!(!command_exists_without_spawning_impl(
            "rg",
            Some(path_env),
            None,
            true,
        ));
        assert!(!command_exists_without_spawning_impl(
            "notes.txt",
            Some(path_env),
            None,
            true,
        ));
        assert!(command_exists_without_spawning_impl(
            cmd_shim.to_str().unwrap(),
            None,
            Some(custom_ext),
            true,
        ));
        assert!(!command_exists_without_spawning_impl(
            plain.to_str().unwrap(),
            None,
            None,
            true,
        ));
    }
}
