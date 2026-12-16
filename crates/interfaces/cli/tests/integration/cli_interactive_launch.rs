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
fn cc01_interactive_routing_non_tty_exit_and_print_mode_precedence() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Interactive flag paired with `--help` routes to TUI option parser and exits 0.
    let help = run(&["-c", "--help"], dir.path());
    assert!(help.status.success(), "{:?}", text(&help.stderr));
    let stdout = text(&help.stdout);
    assert!(
        stdout.contains("--continue") && stdout.contains("--resume") && stdout.contains("/model")
    );

    // 2. Interactive flag on non-TTY fails cleanly with exit 1 (interactive terminal required).
    let non_tty = run(&["-c"], dir.path());
    assert_eq!(non_tty.status.code(), Some(1), "{}", text(&non_tty.stderr));
    assert!(text(&non_tty.stderr).contains("interactive terminal"));

    // 3. `-p` / `--print` wins over `-c` regardless of order (reaches session resolution, never TUI).
    let store_dir = dir.path().join("empty-store");
    let print_wins = run(
        &[
            "-c",
            "-p",
            "--no-config",
            "--store",
            store_dir.to_str().unwrap(),
            "hi",
        ],
        dir.path(),
    );
    assert_eq!(print_wins.status.code(), Some(1));
    let stderr = text(&print_wins.stderr);
    assert!(!stderr.contains("interactive terminal") && stderr.contains("session not found"));
}
