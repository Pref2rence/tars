//! Reopen can omit a child Context only after an earlier scan proved that
//! skipping it cannot hide media errors or affect cleanup.
use crate::connection::Writer;
use crate::error::StoreError;
use crate::multi_agent_codec::{SELECT_AGENT_COLS, decode_agent_row};
use crate::schema;
use crate::schema::idle_agents::stamp;
use crate::types::StoredAgentRow;
use rusqlite::{OptionalExtension, params};

// Match the partial index predicate exactly. Older stores can execute the
// same query using the primary key without building a database-wide index.
pub(crate) const CHILD_HEADERS: &str = "
    SELECT a.session_id,a.agent_id,a.name,a.preset_name,a.interaction,
           a.definition_json,a.material_revision,NULL,'[]',
           NULL,0,0,p.tail,p.checksum
    FROM agents a LEFT JOIN plain_agents p
    ON p.session_id=a.session_id AND p.agent_id=a.agent_id
       AND p.material_revision=a.material_revision
       AND NOT EXISTS(SELECT 1 FROM artifacts WHERE session_id=a.session_id AND agent_id=a.agent_id)
       AND NOT EXISTS(SELECT 1 FROM history_records WHERE session_id=a.session_id AND agent_id=a.agent_id)
    WHERE a.session_id=?1 AND a.agent_id<>a.session_id";

impl Writer {
    /// Project child metadata in creation order. A missing Context denotes
    /// a verified idle child whose version must be checked on first access.
    pub fn reopen_children(
        &self,
        has_pending: impl Fn(&str) -> bool,
    ) -> Result<Vec<StoredAgentRow<Option<String>>>, StoreError> {
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        let any: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE session_id=?1 AND agent_id<>?1)",
            [&self.id],
            |r| r.get(0),
        )?;
        if !any {
            return Ok(Vec::new());
        }
        schema::idle_agents::ensure(&conn)?;
        // Even projecting columns after context_json can walk its overflow
        // pages. Read the small tail from the marker. Definition and identity
        // always come directly from the authoritative agents row.
        let mut headers = conn.prepare(CHILD_HEADERS)?;
        let mut full = conn.prepare(&format!(
            "SELECT {SELECT_AGENT_COLS} FROM agents WHERE session_id=?1 AND agent_id=?2"
        ))?;
        let mut rows = headers.query([&self.id])?;
        let mut children = Vec::new();
        while let Some(row) = rows.next()? {
            let mut child: StoredAgentRow<Option<String>> = decode_agent_row(row)?;
            if !has_pending(&child.agent_id)
                && let Ok(tail) = row.get_ref(12)?.as_str()
                && let Ok(sum) = row.get_ref(13)?.as_blob()
                && sum == stamp(&self.id, &child.agent_id, child.material_revision, tail)
                && let Ok((usage, created, updated)) = serde_json::from_str(tail)
            {
                child.usage_json = usage;
                child.created_at_ms = created;
                child.updated_at_ms = updated;
            } else {
                let mut full_rows = full.query(params![self.id, child.agent_id])?;
                child = decode_agent_row(
                    full_rows
                        .next()?
                        .ok_or(StoreError::NotFound(self.id.clone()))?,
                )?;
            }
            children.push(child);
        }
        children.sort_unstable_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.agent_id.cmp(&b.agent_id))
        });
        Ok(children)
    }

    /// Load only the exact child version selected for deferred restore.
    pub fn idle_context(
        &self,
        agent: &str,
        revision: u64,
    ) -> Result<causa::kernel::Context, StoreError> {
        let (raw, tail, sum): (String, String, Vec<u8>) = {
            let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
            conn.query_row(
                "SELECT context_json,tail,checksum FROM agents JOIN plain_agents
                 USING(session_id,agent_id,material_revision)
                 WHERE session_id=?1 AND agent_id=?2 AND material_revision=?3",
                params![
                    self.id,
                    agent,
                    crate::multi_agent_codec::to_i64(revision, "material_revision")?
                ],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::InvalidDatabase("idle agent changed since reopen".into()))?
        };
        if sum != stamp(&self.id, agent, revision, &tail) {
            return Err(StoreError::InvalidDatabase(
                "invalid idle agent marker".into(),
            ));
        }
        tars_context::material::decode_stored(raw.as_bytes())
            .map_err(|e| StoreError::InvalidDatabase(format!("invalid idle agent context: {e}")))
    }
}
