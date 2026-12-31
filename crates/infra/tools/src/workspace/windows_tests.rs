use super::{
    AtomicWriteError, Workspace, WorkspaceError, complete_workspace_paths, search_workspace_paths,
};
use crate::control::OperationControl;
use crate::operations;
use crate::parameters::{
    EditParams, EditSegment, FindFilesParams, ListParams, Params, ReadParams, WriteParams,
};
use crate::resources::{Counters, ToolResources};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tars_kernel::definition::{WorkspaceToolLimits, WriteToolLimits};

fn root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let physical = dir.path().canonicalize().unwrap();
    (dir, physical)
}

fn control() -> OperationControl {
    let host = ToolResources::new(4);
    let token = tokio_util::sync::CancellationToken::new();
    OperationControl {
        call: causa::kernel::CallControl::new(token.clone(), None),
        dropstop: token,
        counters: Arc::new(Counters::default()),
        host_counters: host.counters.clone(),
    }
}

#[test]
fn windows_workspace_open_and_path_validation_rejects_escapes_and_reserved_names() {
    let (_dir, path) = root();
    std::fs::write(path.join("real.txt"), "inside windows").unwrap();
    let ws = Workspace::open(&path).unwrap();

    for bad in ["../outside", "real/../real", "", "x\0y", "x\\y", "a:stream"] {
        assert!(
            matches!(ws.file(bad), Err(WorkspaceError::InvalidPath)),
            "expected InvalidPath for {bad:?}"
        );
    }
    for reserved in [
        "CON", "CON .txt", "nul.txt", "NUL .log", "COM1", "lpt9.log", ".",
    ] {
        assert!(
            matches!(ws.file(reserved), Err(WorkspaceError::Forbidden)),
            "expected Forbidden for {reserved:?}"
        );
    }

    let mut text = String::new();
    ws.file("./real.txt")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "inside windows");
}

#[test]
fn windows_normalize_path_against_root_handles_drive_and_verbatim_paths() {
    let (_dir, path) = root();
    let ws = Workspace::open(&path).unwrap();
    let root_path = ws.root_path().unwrap();
    let canonical_child = path.join("src").join("main.rs");
    let plain_child = root_path.join("src").join("main.rs");

    assert_eq!(
        Workspace::normalize_path_against_root(Some(&path), canonical_child.to_str().unwrap()),
        Ok("src/main.rs".to_owned())
    );
    assert_eq!(
        Workspace::normalize_path_against_root(Some(root_path), plain_child.to_str().unwrap()),
        Ok("src/main.rs".to_owned())
    );
    assert_eq!(
        Workspace::normalize_path_against_root(Some(&path), plain_child.to_str().unwrap()),
        Ok("src/main.rs".to_owned())
    );
    assert!(Workspace::normalize_path_against_root(Some(&path), "src\\main.rs").is_err());
    assert!(Workspace::normalize_path_against_root(Some(&path), "..\\secret").is_err());
}

#[test]
fn windows_junction_escape_is_rejected_without_following() {
    let (_dir, path) = root();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "outside").unwrap();

    let junction = path.join("escape");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(outside.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "mklink /J should succeed without elevation"
    );

    let ws = Workspace::open(&path).unwrap();
    assert!(matches!(
        ws.directory("escape"),
        Err(WorkspaceError::Forbidden)
    ));
    assert!(matches!(
        ws.file("escape/secret.txt"),
        Err(WorkspaceError::Forbidden)
    ));
    // Workspace::open itself rejects opening through a junction path.
    assert!(matches!(
        Workspace::open(&junction),
        Err(WorkspaceError::Forbidden)
    ));
}

#[test]
fn windows_atomic_write_read_edit_find_list_and_unlink_roundtrip() {
    let (_dir, path) = root();
    std::fs::create_dir(path.join("src")).unwrap();
    std::fs::create_dir(path.join(".git")).unwrap();
    std::fs::write(path.join(".git/config"), "[core]").unwrap();
    std::fs::write(path.join("src/hello.txt"), "line1\r\nline2\r\n").unwrap();

    let ws = Workspace::open(&path).unwrap();
    let limits = WorkspaceToolLimits::default();
    let write_limits = WriteToolLimits::default();
    let observations = Mutex::new(HashMap::new());
    let write_gate = Mutex::new(None);
    let ctrl = control();

    // list_directory
    let list_out = operations::run(
        &ws,
        &Params::List(ListParams {
            path: ".".into(),
            limit: None,
        }),
        &limits,
        &write_limits,
        &observations,
        &ctrl,
        &write_gate,
    )
    .unwrap();
    let names: Vec<&str> = list_out["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"src"));

    // find_files excludes .git
    let find_out = operations::run(
        &ws,
        &Params::Find(FindFilesParams {
            path: None,
            pattern: None,
            max_depth: None,
            max_results: None,
            ignore_case: None,
            include_ignored: None,
        }),
        &limits,
        &write_limits,
        &observations,
        &ctrl,
        &write_gate,
    )
    .unwrap();
    let files: Vec<&str> = find_out["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(files, vec!["src/hello.txt"]);

    // write_file without prior read must be rejected on existing file
    assert!(
        operations::run(
            &ws,
            &Params::Write(WriteParams {
                path: "src/hello.txt".into(),
                content: "overwrite".into(),
            }),
            &limits,
            &write_limits,
            &observations,
            &ctrl,
            &write_gate,
        )
        .is_err()
    );

    // read_file records observation
    let read_out = operations::run(
        &ws,
        &Params::Read(ReadParams {
            path: "src/hello.txt".into(),
            start_line: None,
            max_lines: None,
        }),
        &limits,
        &write_limits,
        &observations,
        &ctrl,
        &write_gate,
    )
    .unwrap();
    assert_eq!(read_out["text"], "line1\r\nline2\r\n");

    // edit_file preserves CRLF and updates atomically
    operations::run(
        &ws,
        &Params::Edit(EditParams {
            path: "src/hello.txt".into(),
            edits: vec![EditSegment {
                old_text: "line2".into(),
                new_text: "line2-edited".into(),
            }],
        }),
        &limits,
        &write_limits,
        &observations,
        &ctrl,
        &write_gate,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(path.join("src/hello.txt")).unwrap(),
        "line1\r\nline2-edited\r\n"
    );

    // create new file atomically & verify NOREPLACE AlreadyExists
    let parent = ws.ensure_parent_directory(&["nested".into()]).unwrap();
    ws.atomic_write(&parent, "fresh.txt", b"hello", None, None, || {
        Ok::<(), ()>(())
    })
    .unwrap();
    assert!(matches!(
        ws.atomic_write(&parent, "fresh.txt", b"again", None, None, || Ok::<(), ()>(
            ()
        )),
        Err(AtomicWriteError::AlreadyExists)
    ));

    // unlink_relative_file removes regular file cleanly
    ws.unlink_relative_file("nested/fresh.txt").unwrap();
    assert!(!path.join("nested/fresh.txt").exists());

    // complete & search workspace paths exclude .git
    let completed = complete_workspace_paths(&path, "", 20);
    assert!(
        completed
            .iter()
            .any(|c| c.relative_path == "src" && c.is_dir)
    );
    assert!(!completed.iter().any(|c| c.relative_path == ".git"));
    let searched = search_workspace_paths(&path, "hello", 20);
    assert_eq!(searched.len(), 1);
    assert_eq!(searched[0].relative_path, "src/hello.txt");
}
