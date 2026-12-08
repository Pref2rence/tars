//! Integration tests for `tars update` CLI surface, help, completions, and argument checks.
//!
//! Live GitHub network requests are never made in tests; end-to-end TLS,
//! redirect allowlist, checksum, tar extraction, and atomic replacement flows
//! are covered in `tars-tools::self_update::tests` against a local HTTPS fixture.

use std::path::Path;
use std::process::Command;

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tars"));
    command
        .env_remove("TARS_CONFIG")
        .env_remove("TARS_MCP_CONFIG")
        .env("TARS_HOME", home.join("data"))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9");
    command
}

#[test]
fn help_and_completions_surface_tars_update() {
    let home = tempfile::tempdir().unwrap();

    let top_help = cli(home.path()).args(["--help"]).output().unwrap();
    assert!(top_help.status.success());
    let top_stdout = text(&top_help.stdout);
    assert!(top_stdout.contains("tars update [--yes]"), "{top_stdout}");
    assert!(
        top_stdout.contains("Download and install the latest verified tars release"),
        "{top_stdout}"
    );

    for help_flag in ["--help", "-h"] {
        let out = cli(home.path())
            .args(["update", help_flag])
            .output()
            .unwrap();
        assert!(out.status.success(), "{help_flag}: {:?}", text(&out.stderr));
        let stdout = text(&out.stdout);
        assert!(stdout.contains("Usage: tars update [--yes]"), "{stdout}");
        assert!(stdout.contains("--yes"), "{stdout}");
        assert!(stdout.contains("SHA256SUMS.txt"), "{stdout}");
    }

    for shell in ["bash", "zsh", "fish"] {
        let out = cli(home.path())
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}: {:?}", text(&out.stderr));
        let stdout = text(&out.stdout);
        assert!(stdout.contains("update"), "{shell}: missing update");
        if shell == "fish" {
            assert!(
                stdout.contains("__fish_seen_subcommand_from update"),
                "fish: missing update subcommand completion"
            );
            assert!(stdout.contains("-l yes"), "fish: missing -l yes");
        } else {
            assert!(stdout.contains("--yes"), "{shell}: missing --yes");
        }
    }

    assert!(!home.path().join("data").exists());
}

#[test]
fn invalid_update_arguments_exit_2_without_network_or_data_dir() {
    let home = tempfile::tempdir().unwrap();

    for (args, expected) in [
        (vec!["update", "--yes", "--yes"], "duplicate option: --yes"),
        (vec!["update", "--bogus"], "unknown option: --bogus"),
        (
            vec!["update", "--config", "a.toml"],
            "unknown option: --config",
        ),
        (vec!["update", "--no-config"], "unknown option: --no-config"),
        (vec!["update", "v0.4.0"], "unexpected argument: v0.4.0"),
    ] {
        let out = cli(home.path()).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let stderr = text(&out.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        assert!(
            stderr.contains("Use tars update --help."),
            "{args:?}: {stderr}"
        );
    }

    assert!(!home.path().join("data").exists());
}
