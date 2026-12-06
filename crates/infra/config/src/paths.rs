//! User-level TARS configuration directory resolution and TOML string escaping.

use std::path::{Path, PathBuf};

/// Resolve the user-level TARS directory from `TARS_HOME` or the home
/// directory (`$HOME/.tars` on Unix/macOS, `%USERPROFILE%\.tars` on Windows).
///
/// `TARS_HOME` is used directly when set to an absolute path; relative or
/// empty values are ignored and fall back to `<home>/.tars` when `HOME` (or
/// `USERPROFILE` on Windows) is an absolute path.
pub fn user_tars_dir() -> Option<PathBuf> {
    let tars_home = std::env::var_os("TARS_HOME").map(PathBuf::from);
    let home = process_home_dir();
    resolve_user_tars_dir(tars_home.as_deref(), home.as_deref())
}

/// Resolve the current process's absolute home directory from `HOME` (or
/// `USERPROFILE` on Windows).
pub fn process_home_dir() -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// Pure path resolution for the user-level TARS directory given candidate
/// `TARS_HOME` and `HOME` paths.
pub fn resolve_user_tars_dir(tars_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    tars_home
        .filter(|path| path.is_absolute())
        .map(Path::to_owned)
        .or_else(|| {
            home.filter(|path| path.is_absolute())
                .map(|path| path.join(".tars"))
        })
}

pub(crate) fn default_path() -> Option<PathBuf> {
    user_tars_dir().map(|dir| dir.join("config.toml"))
}

pub(crate) fn toml_string(value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c == '\u{007F}' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
