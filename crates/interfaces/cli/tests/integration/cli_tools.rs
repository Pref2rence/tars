//! External tool commands through actual CLI processes, without live network.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tars"));
    command
        .env_remove("TARS_CONFIG")
        .env_remove("TARS_MCP_CONFIG")
        .env("TARS_HOME", data_directory(home))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9");
    command
}

fn config_with_source(directory: &Path, rg: &str) -> PathBuf {
    let path = directory.join("config.toml");
    std::fs::write(
        &path,
        format!("version = 1\n[external_tools]\nrg = \"{rg}\"\n"),
    )
    .unwrap();
    path
}

fn empty_bin(directory: &Path) -> PathBuf {
    let bin = directory.join("empty-bin");
    std::fs::create_dir_all(&bin).unwrap();
    bin
}

fn data_directory(home: &Path) -> PathBuf {
    home.join("data")
}

#[test]
fn status_json_and_text_report_source_path_state_and_sandbox_without_downloading() {
    let home = tempfile::tempdir().unwrap();
    let output = cli(home.path())
        .args(["tools", "status", "--json"])
        .env("PATH", empty_bin(home.path()))
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output.stderr));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let tools = value["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "rg");
    assert_eq!(tools[0]["source"], "auto");
    assert_eq!(tools[0]["status"], "unavailable");
    assert_eq!(tools[0]["version"], Value::Null);
    assert!(!tools[0]["reason"].as_str().unwrap().is_empty());
    assert!(value["sandbox"]["available"].is_boolean());
    assert!(!value["sandbox"]["detail"].as_str().unwrap().is_empty());
    if let Some(path) = tools[0]["path"].as_str() {
        let expected_tools = data_directory(home.path()).join("tools");
        assert!(path.starts_with(expected_tools.to_str().unwrap()), "{path}");
        assert!(
            path.ends_with("/rg") || path.ends_with("\\rg.exe"),
            "{path}"
        );
    }
    assert!(!data_directory(home.path()).exists());

    let config = config_with_source(home.path(), "system");
    let sys_text = cli(home.path())
        .args(["tools", "status", "--config"])
        .arg(&config)
        .env("PATH", empty_bin(home.path()))
        .output()
        .unwrap();
    assert!(sys_text.status.success(), "{:?}", text(&sys_text.stderr));
    let stdout = text(&sys_text.stdout);
    assert!(stdout.contains("rg: unavailable (system)") && stdout.contains("not found on PATH"));
    assert!(stdout.contains("sandbox: ") && !data_directory(home.path()).exists());
}

#[test]
fn install_refuses_non_terminal_or_non_managed_source_without_downloading() {
    let home = tempfile::tempdir().unwrap();
    let non_tty = cli(home.path())
        .args(["tools", "install", "rg"])
        .env("PATH", empty_bin(home.path()))
        .output()
        .unwrap();
    assert_eq!(non_tty.status.code(), Some(1));
    assert!(non_tty.stdout.is_empty() && text(&non_tty.stderr).contains("--yes"));
    assert!(!data_directory(home.path()).exists());

    let config = config_with_source(home.path(), "system");
    let non_managed = cli(home.path())
        .args(["tools", "install", "rg", "--yes", "--config"])
        .arg(&config)
        .env("PATH", empty_bin(home.path()))
        .output()
        .unwrap();
    assert_eq!(non_managed.status.code(), Some(1));
    assert!(text(&non_managed.stderr).contains("configured as system"));
    assert!(!data_directory(home.path()).exists());
}
