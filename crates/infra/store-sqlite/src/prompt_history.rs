//! Persistent SQLite prompt history (`prompt_history`) across workspaces.

use crate::connection::SessionStore;
use crate::error::StoreError;
use crate::schema;
use crate::trust::{resolve_workspace_path_for_revoke, sha256_hex};
use crate::types::{MAX_PROMPT_HISTORY_BYTES, MAX_PROMPT_HISTORY_ENTRIES, PromptHistoryItem};
use rusqlite::params;
use std::path::Path;
use tars_kernel::time::current_time_ms;

impl SessionStore {
    /// Record a user prompt in `prompt_history`, sanitizing control characters,
    /// deduplicating within the workspace, and pruning beyond [`MAX_PROMPT_HISTORY_ENTRIES`].
    pub fn record_prompt_history(
        &self,
        workspace_root: Option<&Path>,
        prompt_text: &str,
    ) -> Result<(), StoreError> {
        self.record_prompt_history_with_max(workspace_root, prompt_text, MAX_PROMPT_HISTORY_ENTRIES)
    }

    /// Record a user prompt with an explicit maximum retained row cap.
    pub fn record_prompt_history_with_max(
        &self,
        workspace_root: Option<&Path>,
        prompt_text: &str,
        max_entries: usize,
    ) -> Result<(), StoreError> {
        let Some(cleaned) = sanitize_prompt_text(prompt_text) else {
            return Ok(());
        };
        let ws_hash = canonical_workspace_hash(workspace_root);
        let created_at_ms = i64::try_from(current_time_ms())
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
    pub fn list_prompt_history(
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
/// `trust` while falling back gracefully if canonicalization fails.
pub(crate) fn canonical_workspace_hash(workspace_root: Option<&Path>) -> Option<String> {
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
mod tests;
