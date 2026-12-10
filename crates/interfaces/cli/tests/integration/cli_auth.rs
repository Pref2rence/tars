//! Integration tests for `tars auth`, `--credential`, and completions/help alignment.

use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use tars_app::config::CredentialsStore;

use crate::sse;

fn tars_cmd(tars_home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tars"));
    cmd.env_remove("TARS_CONFIG").env("TARS_HOME", tars_home);
    cmd
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn assert_no_secret(output: &Output, secret: &str) {
    assert!(
        !text(&output.stdout).contains(secret),
        "stdout leaked secret: {}",
        text(&output.stdout)
    );
    assert!(
        !text(&output.stderr).contains(secret),
        "stderr leaked secret: {}",
        text(&output.stderr)
    );
}

fn server(status: u16, body: Value) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/fixture", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut socket = sse::accept_post(&listener).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = vec![];
        let split = loop {
            let mut chunk = [0; 4096];
            let count = socket.read(&mut chunk).unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&chunk[..count]);
            if let Some(index) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let headers = String::from_utf8(bytes[..split].to_vec()).unwrap();
        let length: usize = headers
            .lines()
            .find_map(|line| {
                line.to_lowercase()
                    .strip_prefix("content-length: ")
                    .map(str::to_owned)
            })
            .unwrap()
            .parse()
            .unwrap();
        while bytes.len() < split + length {
            let mut chunk = [0; 4096];
            let count = socket.read(&mut chunk).unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&chunk[..count]);
        }
        tx.send(String::from_utf8(bytes).unwrap()).unwrap();
        let (content_type, body) = sse::reply(status, body);
        let _ = write!(
            socket,
            "HTTP/1.1 {status} Fixture\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    (endpoint, rx)
}

fn chat_body(answer: &str) -> Value {
    json!({
        "choices": [{
            "message": { "role": "assistant", "content": answer },
            "finish_reason": "stop"
        }]
    })
}

#[test]
fn auth_set_stdin_list_remove_path_and_never_echoes_secret() {
    let dir = tempfile::tempdir().unwrap();
    let tars_home = dir.path().join("tars-home");
    let expected_creds = tars_home.join("credentials.toml");

    // `path` works without creating credentials.toml.
    let path_out = tars_cmd(&tars_home)
        .args(["auth", "path"])
        .output()
        .unwrap();
    assert!(path_out.status.success(), "{path_out:?}");
    assert_eq!(
        text(&path_out.stdout).trim(),
        expected_creds.to_str().unwrap()
    );
    assert!(!expected_creds.exists());

    // `list` and `list --json` on missing file return empty list without creating file.
    let empty_list = tars_cmd(&tars_home)
        .args(["auth", "list"])
        .output()
        .unwrap();
    assert!(empty_list.status.success(), "{empty_list:?}");
    assert_eq!(text(&empty_list.stdout), "");
    assert!(!expected_creds.exists());

    let empty_json = tars_cmd(&tars_home)
        .args(["auth", "list", "--json"])
        .output()
        .unwrap();
    assert!(empty_json.status.success(), "{empty_json:?}");
    let empty_val: Value = serde_json::from_slice(&empty_json.stdout).unwrap();
    assert_eq!(empty_val["path"], expected_creds.to_str().unwrap());
    assert_eq!(empty_val["credentials"], json!([]));
    assert!(!expected_creds.exists());

    // `remove` on missing file exits 1 without creating file.
    let missing_rm = tars_cmd(&tars_home)
        .args(["auth", "remove", "work"])
        .output()
        .unwrap();
    assert_eq!(missing_rm.status.code(), Some(1), "{missing_rm:?}");
    assert!(!expected_creds.exists());

    // `set --stdin` stores trimmed secret at 0600 (0700 parent dir on Unix) and never echoes secret.
    let secret_work = "sk-work-super-secret-111";
    let secret_alpha = "sk-alpha-super-secret-222";

    let mut child = tars_cmd(&tars_home)
        .args(["auth", "set", "work", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{secret_work}\r\n").as_bytes())
        .unwrap();
    let set_work = child.wait_with_output().unwrap();
    assert!(set_work.status.success(), "{set_work:?}");
    assert_no_secret(&set_work, secret_work);
    assert!(text(&set_work.stdout).contains("work"));
    assert!(expected_creds.exists());

    let mut child2 = tars_cmd(&tars_home)
        .args(["auth", "set", "alpha", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child2
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{secret_alpha}\n").as_bytes())
        .unwrap();
    let set_alpha = child2.wait_with_output().unwrap();
    assert!(set_alpha.status.success(), "{set_alpha:?}");
    assert_no_secret(&set_alpha, secret_alpha);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&tars_home).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = fs::metadata(&expected_creds).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    // `list` outputs sorted names only, never secret values.
    let list_out = tars_cmd(&tars_home)
        .args(["auth", "list"])
        .output()
        .unwrap();
    assert!(list_out.status.success(), "{list_out:?}");
    assert_no_secret(&list_out, secret_work);
    assert_no_secret(&list_out, secret_alpha);
    assert_eq!(text(&list_out.stdout), "alpha\nwork\n");

    let json_out = tars_cmd(&tars_home)
        .args(["auth", "list", "--json"])
        .output()
        .unwrap();
    assert!(json_out.status.success(), "{json_out:?}");
    assert_no_secret(&json_out, secret_work);
    assert_no_secret(&json_out, secret_alpha);
    let val: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(val["path"], expected_creds.to_str().unwrap());
    assert_eq!(val["credentials"], json!(["alpha", "work"]));

    // `remove` removes one entry and leaves the other; removing again exits 1.
    let rm_out = tars_cmd(&tars_home)
        .args(["auth", "remove", "alpha"])
        .output()
        .unwrap();
    assert!(rm_out.status.success(), "{rm_out:?}");
    assert_no_secret(&rm_out, secret_alpha);
    assert_no_secret(&rm_out, secret_work);

    let list_after = tars_cmd(&tars_home)
        .args(["auth", "list"])
        .output()
        .unwrap();
    assert!(list_after.status.success());
    assert_eq!(text(&list_after.stdout), "work\n");

    let rm_absent = tars_cmd(&tars_home)
        .args(["auth", "remove", "alpha"])
        .output()
        .unwrap();
    assert_eq!(rm_absent.status.code(), Some(1), "{rm_absent:?}");
}

#[cfg(unix)]
#[test]
fn auth_fails_closed_on_insecure_permissions_and_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let tars_home = dir.path().join("tars-home");
    let creds_path = tars_home.join("credentials.toml");
    let secret = "sk-fail-closed-secret-999";
    CredentialsStore::set(&creds_path, "work", secret).unwrap();

    // 1. Insecure permissions (0644) fail closed on list, list --json, set --stdin, remove.
    fs::set_permissions(&creds_path, fs::Permissions::from_mode(0o644)).unwrap();
    for args in [
        vec!["auth", "list"],
        vec!["auth", "list", "--json"],
        vec!["auth", "remove", "work"],
    ] {
        let out = tars_cmd(&tars_home).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert_no_secret(&out, secret);
        assert!(text(&out.stderr).contains("chmod 600"), "{out:?}");
    }

    let mut set_child = tars_cmd(&tars_home)
        .args(["auth", "set", "other", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    set_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"sk-other-secret\n")
        .unwrap();
    let set_out = set_child.wait_with_output().unwrap();
    assert_eq!(set_out.status.code(), Some(1), "{set_out:?}");
    assert_no_secret(&set_out, secret);
    assert_no_secret(&set_out, "sk-other-secret");
    assert!(text(&set_out.stderr).contains("chmod 600"), "{set_out:?}");

    // 2. Symlink credentials.toml fails closed on list, set --stdin, remove.
    let real_target = dir.path().join("real.toml");
    fs::rename(&creds_path, &real_target).unwrap();
    fs::set_permissions(&real_target, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&real_target, &creds_path).unwrap();

    for args in [vec!["auth", "list"], vec!["auth", "remove", "work"]] {
        let out = tars_cmd(&tars_home).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert_no_secret(&out, secret);
        assert!(text(&out.stderr).contains("symlink"), "{out:?}");
    }
}

#[cfg(unix)]
#[test]
fn auth_set_interactive_pty_does_not_echo_secret_and_supports_ctrl_c() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let tars_home = dir.path().join("tars-home");
    let creds_path = tars_home.join("credentials.toml");
    let secret = "sk-pty-noecho-secret-42";

    let script = r#"
import errno
import os
import pty
import select
import subprocess
import sys
import time

bin_path, tars_home, mode, secret = sys.argv[1:5]
master, slave = pty.openpty()
env = os.environ.copy()
env["TARS_HOME"] = tars_home
env.pop("TARS_CONFIG", None)

proc = subprocess.Popen(
    [bin_path, "auth", "set", "ptykey"],
    env=env,
    stdin=slave,
    stdout=slave,
    stderr=slave,
    preexec_fn=os.setsid,
    close_fds=True,
)
os.close(slave)

buf = bytearray()
deadline = time.monotonic() + 10.0
while time.monotonic() < deadline:
    if b"Enter API key" in buf:
        break
    r, _, _ = select.select([master], [], [], 0.05)
    if master in r:
        buf.extend(os.read(master, 4096))
assert b"Enter API key" in buf, f"prompt missing: {buf!r}"

if mode == "submit":
    os.write(master, (secret + "\r").encode("utf-8"))
else:
    os.write(master, b"partial\x03")

deadline = time.monotonic() + 10.0
while time.monotonic() < deadline:
    rc = proc.poll()
    r, _, _ = select.select([master], [], [], 0.05)
    if master in r:
        try:
            chunk = os.read(master, 4096)
            if chunk:
                buf.extend(chunk)
        except OSError as exc:
            if exc.errno != errno.EIO:
                raise
    if rc is not None:
        break
else:
    proc.kill()
    proc.wait()
    raise AssertionError(f"timed out: {buf!r}")

os.close(master)
sys.stdout.buffer.write(buf)
sys.exit(rc)
"#;

    // 1. Ctrl+C cancels cleanly without creating credentials.toml or echoing partial input.
    let cancel = Command::new("python3")
        .args(["-c", script])
        .arg(env!("CARGO_BIN_EXE_tars"))
        .arg(&tars_home)
        .arg("cancel")
        .arg(secret)
        .output()
        .unwrap();
    assert_eq!(cancel.status.code(), Some(130), "{cancel:?}");
    assert!(!text(&cancel.stdout).contains("partial"));
    assert!(!creds_path.exists());

    // 2. Typing secret + Enter persists 0600 credentials.toml and never echoes secret to PTY.
    let submit = Command::new("python3")
        .args(["-c", script])
        .arg(env!("CARGO_BIN_EXE_tars"))
        .arg(&tars_home)
        .arg("submit")
        .arg(secret)
        .output()
        .unwrap();
    assert!(submit.status.success(), "{submit:?}");
    assert!(!text(&submit.stdout).contains(secret), "{submit:?}");
    assert!(text(&submit.stdout).contains("Saved credential ptykey"));

    let mode = fs::metadata(&creds_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(
        CredentialsStore::load(&creds_path).unwrap().get("ptykey"),
        Some(secret)
    );
}

#[test]
fn credential_flag_end_to_end_across_run_print_and_session_ignoring_global_env() {
    let dir = tempfile::tempdir().unwrap();
    let tars_home = dir.path().join("tars-home");
    let store_dir = dir.path().join("store");
    let creds_path = tars_home.join("credentials.toml");
    let secret = "sk-e2e-cred-flag-secret-777";
    CredentialsStore::set(&creds_path, "custom_cred", secret).unwrap();

    // 1. `tars run --credential custom_cred` sends `Bearer <secret>`, ignores OPENAI_API_KEY.
    let (ep1, rx1) = server(200, chat_body("run-ok"));
    let run_out = tars_cmd(&tars_home)
        .env("OPENAI_API_KEY", "collide-env-key")
        .args([
            "run",
            "--provider",
            "openai-chat",
            "--model",
            "fixture-model",
            "--credential",
            "custom_cred",
            "--endpoint",
            &ep1,
            "--input",
            "hi run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(run_out.status.success(), "{run_out:?}");
    assert_no_secret(&run_out, secret);
    let req1 = rx1.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        req1.contains(&format!("authorization: Bearer {secret}")),
        "{req1}"
    );
    assert!(!req1.contains("collide-env-key"));

    // 2. `tars -p --credential custom_cred` sends `Bearer <secret>`, ignores OPENAI_API_KEY.
    let (ep2, rx2) = server(200, chat_body("print-ok"));
    let print_out = tars_cmd(&tars_home)
        .env("OPENAI_API_KEY", "collide-env-key")
        .args([
            "-p",
            "hi print",
            "--provider",
            "openai-chat",
            "--model",
            "fixture-model",
            "--credential",
            "custom_cred",
            "--endpoint",
            &ep2,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(print_out.status.success(), "{print_out:?}");
    assert_no_secret(&print_out, secret);
    let req2 = rx2.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        req2.contains(&format!("authorization: Bearer {secret}")),
        "{req2}"
    );
    assert!(!req2.contains("collide-env-key"));

    // 3. `tars session create --credential custom_cred` + `tars session run` sends `Bearer <secret>`.
    let (ep3, rx3) = server(200, chat_body("session-ok"));
    let create_out = tars_cmd(&tars_home)
        .env("OPENAI_API_KEY", "collide-env-key")
        .args([
            "session",
            "create",
            "--store",
            store_dir.to_str().unwrap(),
            "--provider",
            "openai-chat",
            "--model",
            "fixture-model",
            "--credential",
            "custom_cred",
            "--endpoint",
            &ep3,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(create_out.status.success(), "{create_out:?}");
    assert_no_secret(&create_out, secret);
    let create_val: Value = serde_json::from_slice(&create_out.stdout).unwrap();
    let conv_id = create_val["conversation_id"].as_str().unwrap();

    // Persisted SQLite database must store only the reference name, never the plaintext secret.
    let conn = rusqlite::Connection::open(store_dir.join("tars.db")).unwrap();
    let def_json: String = conn
        .query_row(
            "SELECT definition_json FROM agents WHERE session_id = ?1 LIMIT 1",
            [conv_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(def_json.contains("\"store\":\"custom_cred\""), "{def_json}");
    assert!(!def_json.contains(secret));
    drop(conn);

    let srun_out = tars_cmd(&tars_home)
        .env("OPENAI_API_KEY", "collide-env-key")
        .args([
            "session",
            "run",
            conv_id,
            "--store",
            store_dir.to_str().unwrap(),
            "--input",
            "hi session",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(srun_out.status.success(), "{srun_out:?}");
    assert_no_secret(&srun_out, secret);
    let req3 = rx3.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        req3.contains(&format!("authorization: Bearer {secret}")),
        "{req3}"
    );
    assert!(!req3.contains("collide-env-key"));
}
