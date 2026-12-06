//! Persistent SQLite per-model reasoning effort preferences (`model_reasoning_preferences`).

use crate::connection::SessionStore;
use crate::error::StoreError;
use crate::schema;
use rusqlite::{OptionalExtension, params};
use tars_kernel::definition::{canonicalize_known_effort, validate_reasoning_effort};
use tars_kernel::time::current_time_ms;

fn canonicalize_effort_for_preference(raw: &str) -> Result<String, StoreError> {
    let trimmed = validate_reasoning_effort(raw)
        .map_err(|err| StoreError::InvalidDatabase(err.to_string()))?;
    Ok(canonicalize_known_effort(&trimmed))
}

impl SessionStore {
    /// Record the user's most recently selected reasoning effort for `model`
    /// in `model_reasoning_preferences` so future interactive sessions or model
    /// switches can reuse it when no explicit configuration overrides it.
    pub fn record_model_reasoning_effort(
        &self,
        model: &str,
        effort: &str,
    ) -> Result<(), StoreError> {
        let model = model.trim();
        if model.is_empty() || model.chars().any(char::is_control) {
            return Ok(());
        }
        let canonical = canonicalize_effort_for_preference(effort)?;
        let updated_at_ms = i64::try_from(current_time_ms())
            .map_err(|_| StoreError::InvalidDatabase("updated_at_ms overflows i64".into()))?;

        let conn = schema::open_read_write(self.db_path())?;
        let tx = schema::ImmediateTx::begin(&conn)?;
        conn.execute(
            "INSERT INTO model_reasoning_preferences (model, reasoning_effort, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(model) DO UPDATE SET
                 reasoning_effort = excluded.reasoning_effort,
                 updated_at_ms = excluded.updated_at_ms",
            params![model, &canonical, updated_at_ms],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Read the most recently recorded interactive reasoning effort preference for `model`.
    ///
    /// Never creates `<store_root>/tars.db` when absent and returns `Ok(None)`
    /// for unmigrated schema v1–v7 databases.
    pub fn read_model_reasoning_effort(&self, model: &str) -> Result<Option<String>, StoreError> {
        let model = model.trim();
        if model.is_empty() || model.chars().any(char::is_control) {
            return Ok(None);
        }
        let Some(conn) = schema::open_read_only(self.db_path())? else {
            return Ok(None);
        };
        if schema::read_user_version(&conn)? < 8 {
            return Ok(None);
        }
        conn.query_row(
            "SELECT reasoning_effort
             FROM model_reasoning_preferences
             WHERE model = ?1",
            params![model],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    /// Remove any remembered interactive reasoning effort preference for `model`.
    ///
    /// No-ops cleanly when `<store_root>/tars.db` does not exist yet or is below v8.
    pub fn clear_model_reasoning_effort(&self, model: &str) -> Result<(), StoreError> {
        let model = model.trim();
        if model.is_empty() || model.chars().any(char::is_control) {
            return Ok(());
        }
        let Some(ro_conn) = schema::open_read_only(self.db_path())? else {
            return Ok(());
        };
        if schema::read_user_version(&ro_conn)? < 8 {
            return Ok(());
        }
        drop(ro_conn);

        let conn = schema::open_read_write(self.db_path())?;
        let tx = schema::ImmediateTx::begin(&conn)?;
        conn.execute(
            "DELETE FROM model_reasoning_preferences WHERE model = ?1",
            params![model],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// List all recorded per-model interactive reasoning effort preferences (`model -> effort`).
    ///
    /// Never creates `<store_root>/tars.db` when absent and returns an empty map
    /// for schema v1–v7 databases.
    pub fn list_model_reasoning_efforts(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        let Some(conn) = schema::open_read_only(self.db_path())? else {
            return Ok(std::collections::BTreeMap::new());
        };
        if schema::read_user_version(&conn)? < 8 {
            return Ok(std::collections::BTreeMap::new());
        }
        let mut stmt = conn.prepare(
            "SELECT model, reasoning_effort
             FROM model_reasoning_preferences",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = std::collections::BTreeMap::new();
        for row in rows {
            let (model, effort) = row?;
            out.insert(model, effort);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_reasoning_preferences_roundtrip_overwrites_and_skips_missing_db() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("store"));

        assert_eq!(store.read_model_reasoning_effort("gpt-5.4").unwrap(), None);
        assert!(!store.db_path().exists());

        store
            .record_model_reasoning_effort(" gpt-5.4 ", "HIGH")
            .unwrap();
        assert_eq!(
            store
                .read_model_reasoning_effort("gpt-5.4")
                .unwrap()
                .as_deref(),
            Some("high")
        );

        store
            .record_model_reasoning_effort("gpt-5.4", "off")
            .unwrap();
        assert_eq!(
            store
                .read_model_reasoning_effort("gpt-5.4")
                .unwrap()
                .as_deref(),
            Some("off")
        );
        assert_eq!(
            store
                .read_model_reasoning_effort("claude-sonnet-4-6")
                .unwrap(),
            None
        );

        // Blank/control inputs are ignored without panicking or corrupting rows.
        store.record_model_reasoning_effort("  ", "high").unwrap();
        assert!(
            store
                .record_model_reasoning_effort("gpt-5.4", "   ")
                .is_err()
        );
    }
}
