#[cfg(unix)]
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs;
use std::path::Path;
use std::process::Command;
#[cfg(unix)]
use std::process::Output;

#[cfg(unix)]
#[path = "../../../application/app/tests/common/workspace_http.rs"]
#[allow(dead_code)]
mod wire;

const KEY: &str = "fixture-secret";

fn tars_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tars"))
}

fn cli(store: &Path, home: &Path) -> Command {
    let mut cmd = tars_bin();
    cmd.env("TARS_TEST_KEY", KEY)
        .env("TARS_HOME", home)
        .env_remove("TARS_CONFIG")
        .args(["session"]);
    let _ = store;
    cmd
}

#[cfg(unix)]
fn json_out(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON stdout ({err}): stdout={:?} stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn rewind_help_argument_validation_and_shell_completions() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let home = dir.path().join("tars-home");

    // 1. Subcommand and parent help outputs.
    for args in [
        vec!["session", "rewind", "--help"],
        vec!["session", "rewind", "-h"],
        vec!["session", "rewind", "some-id", "--help"],
    ] {
        let out = tars_bin().args(&args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("Usage: tars session rewind <conversation-id>"));
        assert!(stdout.contains("--list"));
        assert!(stdout.contains("--checkpoint"));
        assert!(stdout.contains("--turn"));
        assert!(stdout.contains("--mode"));
        assert!(stdout.contains("--force"));
    }

    let parent_help = tars_bin().args(["session", "--help"]).output().unwrap();
    assert!(parent_help.status.success());
    assert!(
        String::from_utf8_lossy(&parent_help.stdout).contains("tars session rewind"),
        "{}",
        String::from_utf8_lossy(&parent_help.stdout)
    );

    // 2. Argument validation errors (exit 2).
    let store_str = store.to_str().unwrap();
    let cases: &[(&[&str], &str)] = &[
        (
            &["rewind", "abc", "--no-config", "--store", store_str],
            "choose one of --list, --checkpoint <id>, or --turn <n>",
        ),
        (
            &[
                "rewind",
                "abc",
                "--no-config",
                "--store",
                store_str,
                "--list",
                "--mode",
                "files",
            ],
            "--list conflicts with",
        ),
        (
            &[
                "rewind",
                "abc",
                "--no-config",
                "--store",
                store_str,
                "--list",
                "--force",
            ],
            "--list conflicts with",
        ),
        (
            &[
                "rewind",
                "abc",
                "--no-config",
                "--store",
                store_str,
                "--checkpoint",
                "cp1",
                "--turn",
                "1",
            ],
            "--checkpoint conflicts with --turn",
        ),
        (
            &[
                "rewind",
                "abc",
                "--no-config",
                "--store",
                store_str,
                "--turn",
                "0",
            ],
            "--turn must be a positive integer",
        ),
        (
            &[
                "rewind",
                "abc",
                "--no-config",
                "--store",
                store_str,
                "--turn",
                "1",
                "--mode",
                "invalid",
            ],
            "--mode must be conversation, files, or both",
        ),
    ];
    for (args, expected) in cases {
        let out = cli(&store, &home).args(*args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected),
            "{args:?}: expected '{expected}' in '{stderr}'"
        );
    }

    // 3. Shell completions include `rewind` and all rewind flags.
    for shell in ["bash", "zsh", "fish"] {
        let out = tars_bin().args(["completions", shell]).output().unwrap();
        assert!(out.status.success(), "{shell}: {out:?}");
        let script = String::from_utf8_lossy(&out.stdout);
        assert!(script.contains("rewind"), "{shell} missing rewind");
        let expected_flags = if shell == "fish" {
            ["-l list", "-l checkpoint", "-l turn", "-l mode", "-l force"]
        } else {
            ["--list", "--checkpoint", "--turn", "--mode", "--force"]
        };
        for flag in expected_flags {
            assert!(script.contains(flag), "{shell} missing {flag}");
        }
        assert!(script.contains("conversation files both"), "{shell}");
    }
}

#[cfg(unix)]
#[test]
fn session_rewind_list_modes_conflict_force_and_compaction_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let home = dir.path().join("tars-home");
    let ws = dir.path().join("ws");
    fs::create_dir(&ws).unwrap();
    fs::write(ws.join("a.txt"), "initial\n").unwrap();

    let fixture = wire::Fixture::new(
        "openai-chat",
        vec![
            // Turn 1: read a.txt, write turn1
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                json!({"path": "a.txt", "content": "turn1\n"}),
            ),
            wire::Reply::Answer,
            // Turn 2: read a.txt (new CLI process), write turn2 + created.txt
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                json!({"path": "a.txt", "content": "turn2\n"}),
            ),
            wire::Reply::Call(
                "write_file".into(),
                json!({"path": "created.txt", "content": "created\n"}),
            ),
            wire::Reply::Answer,
            // Turn 3 (after rewinding turn 2): read a.txt (new CLI process), write turn3
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                json!({"path": "a.txt", "content": "turn3\n"}),
            ),
            wire::Reply::Answer,
            // Turn 4 (after forcing both rewind on turn 3): read a.txt, write turn4
            wire::Reply::Read("a.txt"),
            wire::Reply::Call(
                "write_file".into(),
                json!({"path": "a.txt", "content": "turn4\n"}),
            ),
            wire::Reply::Answer,
            // Compaction after turn 4
            wire::Reply::Summary("Compacted summary brief."),
        ],
        None,
    );
    fixture.release();

    // Create session.
    let create = cli(&store, &home)
        .args([
            "create",
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--provider",
            "openai-chat",
            "--model",
            "fixture-model",
            "--api-key-env",
            "TARS_TEST_KEY",
            "--endpoint",
            &fixture.endpoint,
            "--workspace",
            ws.to_str().unwrap(),
            "--tools",
            "read_file,write_file",
            "--permission-mode",
            "full-access",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    let id = json_out(&create)["conversation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let short_prefix = &id[..8];

    // Turn 1
    let r1 = cli(&store, &home)
        .args([
            "run",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--input",
            "turn one",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(r1.status.success(), "{r1:?}");

    // Turn 2
    let r2 = cli(&store, &home)
        .args([
            "run",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--input",
            "turn two",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(r2.status.success(), "{r2:?}");
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "turn2\n");
    assert!(ws.join("created.txt").exists());

    // `--list --json` using `latest` selector.
    let list_json = cli(&store, &home)
        .args([
            "rewind",
            "latest",
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--list",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(list_json.status.success(), "{list_json:?}");
    let list_val = json_out(&list_json);
    assert_eq!(list_val["status"], "listed");
    let cps = list_val["checkpoints"].as_array().unwrap();
    assert_eq!(cps.len(), 2);
    assert_eq!(cps[0]["turn_seq"], 2);
    assert_eq!(cps[1]["turn_seq"], 1);
    assert_eq!(cps[0]["can_rewind_conversation"], true);
    let cp1_id = cps[1]["checkpoint_id"].as_str().unwrap().to_owned();
    let cp2_id = cps[0]["checkpoint_id"].as_str().unwrap().to_owned();
    let unique_cp2_prefix_len = (1..=cp2_id.len())
        .find(|&len| !cp1_id.starts_with(&cp2_id[..len]))
        .unwrap_or(cp2_id.len());
    let cp2_prefix = &cp2_id[..unique_cp2_prefix_len.max(8)];

    // Human-readable `--list` with short session prefix.
    let list_human = cli(&store, &home)
        .args([
            "rewind",
            short_prefix,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--list",
        ])
        .output()
        .unwrap();
    assert!(list_human.status.success(), "{list_human:?}");
    let list_text = String::from_utf8_lossy(&list_human.stdout);
    assert!(list_text.contains("turn #2"), "{list_text}");
    assert!(list_text.contains("turn #1"), "{list_text}");

    // 1. `--checkpoint <prefix> --mode files` restores files from before turn 2 without touching Context.
    let files = cli(&store, &home)
        .args([
            "rewind",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--checkpoint",
            cp2_prefix,
            "--mode",
            "files",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(files.status.success(), "{files:?}");
    let files_val = json_out(&files);
    assert_eq!(files_val["checkpoint_id"], cp2_id);
    assert_eq!(files_val["mode"], "files");
    assert_eq!(files_val["blocks_removed"], 0);
    assert_eq!(files_val["restored_files"], json!(["a.txt"]));
    assert_eq!(files_val["removed_files"], json!(["created.txt"]));
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "turn1\n");
    assert!(!ws.join("created.txt").exists());

    // 2. `--turn 2 --mode conversation` rolls back Context without modifying files.
    let conv = cli(&store, &home)
        .args([
            "rewind",
            short_prefix,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--turn",
            "2",
            "--mode",
            "conversation",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(conv.status.success(), "{conv:?}");
    let conv_val = json_out(&conv);
    assert_eq!(conv_val["mode"], "conversation");
    assert!(conv_val["blocks_removed"].as_u64().unwrap() > 0);
    assert_eq!(conv_val["restored_files"], json!([]));
    assert_eq!(conv_val["removed_files"], json!([]));
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "turn1\n");

    // Turn 3 (turn_seq == 2) writes turn3\n.
    let r3 = cli(&store, &home)
        .args([
            "run",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--input",
            "turn three",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(r3.status.success(), "{r3:?}");
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "turn3\n");

    // 3. Conflict detection without --force, then success with default mode (both) + --force.
    fs::write(ws.join("a.txt"), "manual edit\n").unwrap();
    let conflict = cli(&store, &home)
        .args([
            "rewind",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--turn",
            "2",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(1), "{conflict:?}");
    let conflict_val = json_out(&conflict);
    assert_eq!(conflict_val["status"], "conflict");
    assert_eq!(conflict_val["conflict_files"], json!(["a.txt"]));
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("a.txt"),
        "{}",
        String::from_utf8_lossy(&conflict.stderr)
    );
    assert_eq!(
        fs::read_to_string(ws.join("a.txt")).unwrap(),
        "manual edit\n"
    );

    let forced_both = cli(&store, &home)
        .args([
            "rewind",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--turn",
            "2",
            "--force",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(forced_both.status.success(), "{forced_both:?}");
    let forced_both_val = json_out(&forced_both);
    assert_eq!(forced_both_val["status"], "rewound");
    assert_eq!(forced_both_val["mode"], "both");
    assert!(forced_both_val["blocks_removed"].as_u64().unwrap() > 0);
    assert_eq!(forced_both_val["restored_files"], json!(["a.txt"]));
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "turn1\n");

    // Turn 4 writes turn4\n, then compact, then verify compaction boundary blocks both but allows files.
    let r4 = cli(&store, &home)
        .args([
            "run",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--input",
            "turn four",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(r4.status.success(), "{r4:?}");
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "turn4\n");

    let compact = cli(&store, &home)
        .args([
            "compact",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(compact.status.success(), "{compact:?}");

    let blocked = cli(&store, &home)
        .args([
            "rewind",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--turn",
            "2",
            "--mode",
            "both",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(blocked.status.code(), Some(1), "{blocked:?}");
    let blocked_val = json_out(&blocked);
    assert_eq!(blocked_val["status"], "blocked");
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("rewind blocked"),
        "{}",
        String::from_utf8_lossy(&blocked.stderr)
    );

    // Manual edit + `--mode files --force` succeeds even across compaction boundary.
    fs::write(ws.join("a.txt"), "manual edit\n").unwrap();
    let forced = cli(&store, &home)
        .args([
            "rewind",
            &id,
            "--no-config",
            "--store",
            store.to_str().unwrap(),
            "--turn",
            "2",
            "--mode",
            "files",
            "--force",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(forced.status.success(), "{forced:?}");
    let forced_val = json_out(&forced);
    assert_eq!(forced_val["status"], "rewound");
    assert_eq!(forced_val["mode"], "files");
    assert_eq!(forced_val["blocks_removed"], 0);
    assert_eq!(forced_val["restored_files"], json!(["a.txt"]));
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "turn1\n");
}
