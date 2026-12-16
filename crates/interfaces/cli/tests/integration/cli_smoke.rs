use std::process::{Command, Output};

fn run(arguments: &[&str], directory: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tars"))
        .args(arguments)
        .current_dir(directory)
        .env("TMPDIR", directory)
        .env("TARS_HOME", directory.join("tars-home"))
        .env_remove("TARS_CONFIG")
        .output()
        .expect("run built TARS executable")
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn help_version_and_argument_errors_remain_available_without_files() {
    let directory = tempfile::tempdir().unwrap();

    let bare = run(&[], directory.path());
    assert!(bare.status.success() && bare.stderr.is_empty());
    assert!(text(&bare.stdout).contains("Usage: tars [interactive options]"));

    let version = run(&["--version"], directory.path());
    assert!(version.status.success());
    assert_eq!(
        text(&version.stdout),
        format!("tars {}\n", env!("CARGO_PKG_VERSION"))
    );

    let unknown = run(&["unknown"], directory.path());
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty() && text(&unknown.stderr).contains("Unsupported arguments"));

    let bad_update = run(&["update", "--bogus"], directory.path());
    assert_eq!(bad_update.status.code(), Some(2));
    assert!(
        bad_update.stdout.is_empty()
            && text(&bad_update.stderr).contains("Use tars update --help.")
    );
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn interactive_flags_forward_to_tui_and_respect_non_tty_and_store_isolation() {
    let directory = tempfile::tempdir().unwrap();
    let store_dir = directory.path().join("isolated-store");
    let non_tty = run(
        &["--no-config", "--store", store_dir.to_str().unwrap()],
        directory.path(),
    );
    assert_eq!(non_tty.status.code(), Some(1));
    assert!(text(&non_tty.stderr).contains("interactive terminal"));
    assert!(!directory.path().join("tars-home").exists());
}
