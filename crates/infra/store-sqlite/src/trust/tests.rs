use super::*;
use std::fs;
use tars_kernel::policy::MAX_RULES_FILE_BYTES;

#[test]
fn trust_record_roundtrip_persists_in_sqlite_without_touching_session_listing() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    assert_eq!(store.read_workspace_rules_trust(&workspace).unwrap(), None);
    // Read-only lookup must not create tars.db prematurely.
    assert!(!store.db_path().exists());

    let content =
        "version = 1\n[[command]]\nprefix = [\"cargo\", \"test\"]\ndecision = \"allow\"\n";
    store
        .write_workspace_rules_trust(&workspace, content)
        .unwrap();
    assert!(store.db_path().exists());

    assert_eq!(
        store.read_workspace_rules_trust(&workspace).unwrap(),
        Some(content.to_owned())
    );

    // Second trust kind is stored independently for the same workspace.
    let agents_manifest = "explore.md=abc123\n";
    store
        .write_workspace_trust(&workspace, TRUST_KIND_WORKSPACE_AGENTS, agents_manifest)
        .unwrap();
    assert_eq!(
        store
            .read_workspace_trust(&workspace, TRUST_KIND_WORKSPACE_AGENTS)
            .unwrap(),
        Some(agents_manifest.to_owned())
    );
    assert_eq!(
        store.read_workspace_rules_trust(&workspace).unwrap(),
        Some(content.to_owned())
    );

    // SessionStore::list_summaries() must stay empty when only workspace_trust rows exist.
    assert!(store.list_summaries().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn trust_record_uses_canonical_workspace_path_across_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let real_ws = dir.path().join("real-workspace");
    let link_ws = dir.path().join("link-workspace");
    fs::create_dir_all(&real_ws).unwrap();
    std::os::unix::fs::symlink(&real_ws, &link_ws).unwrap();

    let content = "version = 1\n";
    store
        .write_workspace_rules_trust(&link_ws, content)
        .unwrap();
    assert_eq!(
        store.read_workspace_rules_trust(&real_ws).unwrap(),
        Some(content.to_owned())
    );
}

#[test]
fn trust_record_rejects_mismatched_workspace_root_tampered_digest_and_oversized_content() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("store"));
    let ws_a = dir.path().join("ws-a");
    let ws_b = dir.path().join("ws-b");
    fs::create_dir_all(&ws_a).unwrap();
    fs::create_dir_all(&ws_b).unwrap();

    let too_large = "x".repeat(MAX_RULES_FILE_BYTES + 1);
    assert!(matches!(
        store.write_workspace_rules_trust(&ws_a, &too_large),
        Err(StoreError::RecordTooLarge {
            limit: MAX_RULES_FILE_BYTES
        })
    ));

    store
        .write_workspace_rules_trust(&ws_a, "version = 1\n")
        .unwrap();
    let canon_a = fs::canonicalize(&ws_a).unwrap();
    let canon_b = fs::canonicalize(&ws_b).unwrap();
    let hash_a = sha256_hex(canon_a.as_os_str().as_encoded_bytes());
    let conn = schema::open_read_write(store.db_path()).unwrap();
    conn.execute(
        "UPDATE workspace_trust SET workspace_root = ?1 WHERE workspace_hash = ?2",
        params![canon_b.to_str().unwrap(), hash_a],
    )
    .unwrap();
    assert_eq!(store.read_workspace_rules_trust(&ws_a).unwrap(), None);

    // Restore workspace_root but tamper with content without updating content_sha256.
    conn.execute(
        "UPDATE workspace_trust SET workspace_root = ?1, content = 'tampered' WHERE workspace_hash = ?2",
        params![canon_a.to_str().unwrap(), hash_a],
    )
    .unwrap();
    assert_eq!(store.read_workspace_rules_trust(&ws_a).unwrap(), None);
}
