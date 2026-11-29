//! Persistent SQLite prompt history (`prompt_history`) across workspaces.

use super::{
    SessionStore, StoreError, schema,
    trust::{resolve_workspace_path_for_revoke, sha256_hex},
};
use rusqlite::params;
use std::path::Path;

/// Maximum number of prompt history entries retained across all workspaces.
pub const MAX_PROMPT_HISTORY_ENTRIES: usize = 2_000;

/// Maximum UTF-8 byte length stored for a single prompt history entry.
pub const MAX_PROMPT_HISTORY_BYTES: usize = 16 * 1024;

/// A persisted user prompt history entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptHistoryItem {
    /// Monotonic SQLite row identifier (`prompt_history.id`).
    pub id: i64,
    /// Whether this entry belongs to the requested workspace context.
    pub matches_workspace: bool,
    /// Sanitized prompt text.
    pub prompt_text: String,
    /// Unix epoch timestamp in milliseconds when the entry was recorded.
    pub created_at_ms: u64,
}

impl SessionStore {
    /// Record a user prompt in `prompt_history`, sanitizing control characters,
    /// deduplicating within the workspace, and pruning beyond [`MAX_PROMPT_HISTORY_ENTRIES`].
    pub(crate) fn record_prompt_history(
        &self,
        workspace_root: Option<&Path>,
        prompt_text: &str,
    ) -> Result<(), StoreError> {
        self.record_prompt_history_with_max(workspace_root, prompt_text, MAX_PROMPT_HISTORY_ENTRIES)
    }

    pub(crate) fn record_prompt_history_with_max(
        &self,
        workspace_root: Option<&Path>,
        prompt_text: &str,
        max_entries: usize,
    ) -> Result<(), StoreError> {
        let Some(cleaned) = sanitize_prompt_text(prompt_text) else {
            return Ok(());
        };
        let ws_hash = canonical_workspace_hash(workspace_root);
        let created_at_ms = i64::try_from(crate::time::current_time_ms())
            .map_err(|_| StoreError::InvalidDatabase("created_at_ms overflows i64".into()))?;

        let conn = schema::open_read_write(self.db_path())?;
        let tx = schema::ImmediateTx::begin(&conn)?;
        match ws_hash.as_deref() {
            Some(hash) => {
                conn.execute(
                    "DELETE FROM prompt_history
                     WHERE workspace_hash = ?1 AND prompt_text = ?2",
                    params![hash, &cleaned],
                )?;
            }
            None => {
                conn.execute(
                    "DELETE FROM prompt_history
                     WHERE workspace_hash IS NULL AND prompt_text = ?1",
                    params![&cleaned],
                )?;
            }
        }
        conn.execute(
            "INSERT INTO prompt_history (workspace_hash, prompt_text, created_at_ms)
             VALUES (?1, ?2, ?3)",
            params![ws_hash.as_deref(), &cleaned, created_at_ms],
        )?;
        let keep = i64::try_from(max_entries).unwrap_or(i64::MAX);
        conn.execute(
            "DELETE FROM prompt_history
             WHERE id NOT IN (
                 SELECT id FROM prompt_history
                 ORDER BY id DESC
                 LIMIT ?1
             )",
            params![keep],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// List recorded user prompt history newest-first.
    ///
    /// Never creates `<store_root>/tars.db` when absent and returns an empty list
    /// for unmigrated schema v1–v3 databases.
    pub(crate) fn list_prompt_history(
        &self,
        workspace_root: Option<&Path>,
        current_workspace_only: bool,
        limit: usize,
    ) -> Result<Vec<PromptHistoryItem>, StoreError> {
        let Some(conn) = schema::open_read_only(self.db_path())? else {
            return Ok(Vec::new());
        };
        if schema::read_user_version(&conn)? < 4 {
            return Ok(Vec::new());
        }
        if limit == 0 {
            return Ok(Vec::new());
        }

        let target_hash = canonical_workspace_hash(workspace_root);
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<PromptHistoryItem> {
            let row_hash: Option<String> = row.get(1)?;
            let prompt_text: String = row.get(2)?;
            let raw_ts: i64 = row.get(3)?;
            Ok(PromptHistoryItem {
                id: row.get(0)?,
                matches_workspace: row_hash == target_hash,
                prompt_text,
                created_at_ms: u64::try_from(raw_ts).unwrap_or(0),
            })
        };

        if current_workspace_only {
            match target_hash.as_deref() {
                Some(hash) => {
                    let mut stmt = conn.prepare(
                        "SELECT id, workspace_hash, prompt_text, created_at_ms
                         FROM prompt_history
                         WHERE workspace_hash = ?1
                         ORDER BY id DESC
                         LIMIT ?2",
                    )?;
                    let rows = stmt.query_map(params![hash, sql_limit], map_row)?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
                }
                None => {
                    let mut stmt = conn.prepare(
                        "SELECT id, workspace_hash, prompt_text, created_at_ms
                         FROM prompt_history
                         WHERE workspace_hash IS NULL
                         ORDER BY id DESC
                         LIMIT ?1",
                    )?;
                    let rows = stmt.query_map(params![sql_limit], map_row)?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
                }
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, workspace_hash, prompt_text, created_at_ms
                 FROM prompt_history
                 ORDER BY id DESC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![sql_limit], map_row)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        }
    }
}

/// Compute the canonical SHA-256 hex digest for `workspace_root`, matching
/// `store::trust` while falling back gracefully if canonicalization fails.
pub(super) fn canonical_workspace_hash(workspace_root: Option<&Path>) -> Option<String> {
    let path = workspace_root?;
    if path.as_os_str().is_empty() {
        return None;
    }
    let resolved = resolve_workspace_path_for_revoke(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    Some(sha256_hex(resolved.as_os_str().as_encoded_bytes()))
}

/// Strip disallowed ASCII control characters (preserving `\n` and `\t`), reject
/// whitespace-only prompts, and clamp to [`MAX_PROMPT_HISTORY_BYTES`] at a UTF-8 boundary.
fn sanitize_prompt_text(prompt_text: &str) -> Option<String> {
    let mut cleaned: String = prompt_text
        .chars()
        .filter(|&ch| !ch.is_ascii_control() || matches!(ch, '\n' | '\t'))
        .collect();
    if cleaned.trim().is_empty() {
        return None;
    }
    if cleaned.len() > MAX_PROMPT_HISTORY_BYTES {
        let end = cleaned.floor_char_boundary(MAX_PROMPT_HISTORY_BYTES);
        cleaned.truncate(end);
    }
    if cleaned.trim().is_empty() {
        return None;
    }
    Some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn prompt_history_ignores_whitespace_and_sanitizes_control_chars_and_clamps_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("store"));
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        // Whitespace-only (and control-chars-only) inputs are ignored without creating tars.db.
        for empty in ["", "   ", "\n\t  ", "\x00\x1b[31m   \r"] {
            let input = if empty == "\x00\x1b[31m   \r" {
                "\x00\x1b\x07  \r\n\t"
            } else {
                empty
            };
            store.record_prompt_history(Some(&ws), input).unwrap();
        }
        assert!(!store.db_path().exists());

        // Disallowed control chars are stripped while \n and \t are preserved.
        store
            .record_prompt_history(Some(&ws), "hello\x00\x1b\r\n\tworld\x7f!")
            .unwrap();
        let items = store.list_prompt_history(Some(&ws), true, 10).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].prompt_text, "hello\n\tworld!");
        assert!(items[0].matches_workspace);
        assert!(items[0].created_at_ms > 0);

        // Multi-byte UTF-8 input exceeding MAX_PROMPT_HISTORY_BYTES is clamped cleanly on char boundary.
        let long_prompt = "é".repeat(MAX_PROMPT_HISTORY_BYTES); // 2 bytes per char -> 32 KiB
        store
            .record_prompt_history(Some(&ws), &long_prompt)
            .unwrap();
        let items = store.list_prompt_history(Some(&ws), true, 10).unwrap();
        assert!(items[0].prompt_text.len() <= MAX_PROMPT_HISTORY_BYTES);
        assert_eq!(items[0].prompt_text.len(), MAX_PROMPT_HISTORY_BYTES);
        assert!(items[0].prompt_text.chars().all(|c| c == 'é'));

        // Odd byte offset boundary with 3-byte char ('中') must floor below MAX_PROMPT_HISTORY_BYTES.
        let prefix = "a";
        let repeated_cjk = "中".repeat(MAX_PROMPT_HISTORY_BYTES);
        let odd_boundary_prompt = format!("{prefix}{repeated_cjk}");
        store
            .record_prompt_history(Some(&ws), &odd_boundary_prompt)
            .unwrap();
        let items = store.list_prompt_history(Some(&ws), true, 10).unwrap();
        assert!(items[0].prompt_text.len() <= MAX_PROMPT_HISTORY_BYTES);
        assert_eq!(
            items[0].prompt_text.len(),
            1 + ((MAX_PROMPT_HISTORY_BYTES - 1) / 3) * 3
        );
    }

    #[test]
    fn prompt_history_deduplicates_within_workspace_and_filters_across_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("store"));
        let ws_a = dir.path().join("ws-a");
        let ws_b = dir.path().join("ws-b");
        let missing_ws = dir.path().join("missing-ws");
        fs::create_dir_all(&ws_a).unwrap();
        fs::create_dir_all(&ws_b).unwrap();

        store.record_prompt_history(Some(&ws_a), "first").unwrap();
        store.record_prompt_history(Some(&ws_a), "second").unwrap();
        // Duplicate in same workspace promotes "first" to newest without keeping old row.
        store.record_prompt_history(Some(&ws_a), "first").unwrap();
        // Same text in a different workspace remains distinct.
        store.record_prompt_history(Some(&ws_b), "first").unwrap();
        // Global (no workspace) and missing workspace directory both work without crashing.
        store.record_prompt_history(None, "global prompt").unwrap();
        store
            .record_prompt_history(Some(&missing_ws), "missing dir prompt")
            .unwrap();

        let a_only = store.list_prompt_history(Some(&ws_a), true, 20).unwrap();
        assert_eq!(
            a_only
                .iter()
                .map(|i| (i.prompt_text.as_str(), i.matches_workspace))
                .collect::<Vec<_>>(),
            vec![("first", true), ("second", true)]
        );

        let all_from_a = store.list_prompt_history(Some(&ws_a), false, 20).unwrap();
        assert_eq!(
            all_from_a
                .iter()
                .map(|i| (i.prompt_text.as_str(), i.matches_workspace))
                .collect::<Vec<_>>(),
            vec![
                ("missing dir prompt", false),
                ("global prompt", false),
                ("first", false),
                ("first", true),
                ("second", true),
            ]
        );

        let missing_only = store
            .list_prompt_history(Some(&missing_ws), true, 20)
            .unwrap();
        assert_eq!(missing_only.len(), 1);
        assert_eq!(missing_only[0].prompt_text, "missing dir prompt");
        assert!(missing_only[0].matches_workspace);

        let global_only = store.list_prompt_history(None, true, 20).unwrap();
        assert_eq!(global_only.len(), 1);
        assert_eq!(global_only[0].prompt_text, "global prompt");
        assert!(global_only[0].matches_workspace);
    }

    #[test]
    fn prompt_history_prunes_oldest_rows_beyond_cap() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("store"));
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        for i in 1..=5 {
            store
                .record_prompt_history_with_max(Some(&ws), &format!("prompt-{i}"), 3)
                .unwrap();
        }

        let items = store.list_prompt_history(Some(&ws), false, 10).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|i| i.prompt_text.as_str())
                .collect::<Vec<_>>(),
            vec!["prompt-5", "prompt-4", "prompt-3"]
        );
    }
}
