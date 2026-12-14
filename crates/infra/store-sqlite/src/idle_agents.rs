//! Verified idle children need only their listing metadata until first access.
use crate::connection::Writer;
use crate::error::StoreError;
use crate::multi_agent_codec::{SELECT_AGENT_COLS, ValidatedMaterials, decode_agent_row};
use crate::schema;
use crate::schema::idle_agents::stamp;
use crate::types::StoredAgentRow;
use rusqlite::{OptionalExtension, params};
use tars_execution::events::AgentInteraction;
use tars_kernel::definition::SessionDefinition;
use tars_kernel::history::HistoryRecordEntry;

type Child = StoredAgentRow<Option<String>>;

pub(crate) fn parse_valid_definition(raw: &str) -> Result<SessionDefinition, StoreError> {
    let definition: SessionDefinition = serde_json::from_str(raw)?;
    definition
        .validate()
        .map_err(|err| StoreError::Definition(std::sync::Arc::new(err)))?;
    Ok(definition)
}

// The primary key covers this scan even in pre-index databases. Triggers evict
// the marker on every agent write, including same-revision replacements.
pub(crate) const CHILD_HEADERS: &str = "
    SELECT a.agent_id,p.material_revision,p.tail,p.checksum,
           EXISTS(SELECT 1 FROM artifacts WHERE session_id=a.session_id AND agent_id=a.agent_id)
           OR EXISTS(SELECT 1 FROM history_records WHERE session_id=a.session_id AND agent_id=a.agent_id)
    FROM agents a LEFT JOIN plain_agents p
    ON p.session_id=a.session_id AND p.agent_id=a.agent_id
    WHERE a.session_id=?1 AND a.agent_id<>?1";

#[derive(serde::Deserialize, serde::Serialize)]
struct Summary {
    name: String,
    preset: Option<String>,
    interaction: AgentInteraction,
    usage: Option<String>,
    created: u64,
    updated: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    media: Vec<(String, usize)>,
}

// Use the same reference rules as reopen cleanup. A child can have a
// reference even when its artifact is missing from the database.
pub(crate) fn eligible(materials: &ValidatedMaterials) -> bool {
    if materials.has_history {
        return false;
    }
    let mut refs = std::collections::HashSet::new();
    crate::history::collect_referenced_artifact_ids(materials.context.blocks(), &mut refs);
    refs.is_empty()
}

// Run after the agent write has evicted its previous marker. Read back the
// stored header values (including MAX(updated_at_ms, ...)), never the Context.
pub(crate) fn remember_written(
    conn: &rusqlite::Connection,
    session: &str,
    agent: &str,
) -> Result<(), StoreError> {
    schema::idle_agents::ensure(conn)?;
    let mut stmt = conn.prepare(
        "SELECT session_id,agent_id,name,preset_name,interaction,
                definition_json,material_revision,NULL,'[]',usage_json,created_at_ms,updated_at_ms
         FROM agents WHERE session_id=?1 AND agent_id=?2",
    )?;
    let mut rows = stmt.query(params![session, agent])?;
    let row = rows
        .next()?
        .ok_or_else(|| StoreError::NotFound(agent.to_owned()))?;
    if let Some((revision, tail)) = summary(&decode_agent_row(row)?)? {
        schema::idle_agents::remember(conn, session, agent, revision, &tail)?;
    }
    Ok(())
}

// A malformed definition is skipped by the coordinator. Never promote such a
// child into the directory just because its media scan succeeded.
pub(crate) fn summary(row: &Child) -> Result<Option<(u64, String)>, StoreError> {
    encode_summary(row, None)
}

// Older clients must reject these markers even if all dependency rows vanish.
// Only a complete scan can supply the verified media sizes.
pub(crate) fn encode_summary(
    row: &Child,
    dependencies: Option<Vec<(String, usize)>>,
) -> Result<Option<(u64, String)>, StoreError> {
    let Some(raw) = &row.definition_json else {
        return Ok(None);
    };
    if parse_valid_definition(raw).is_err() {
        return Ok(None);
    }
    let extended = dependencies.is_some();
    let tail = serde_json::to_string(&Summary {
        media: dependencies.unwrap_or_default(),
        name: row.name.clone(),
        preset: row.preset_name.clone(),
        interaction: row.interaction,
        usage: row.usage_json.clone(),
        created: row.created_at_ms,
        updated: row.updated_at_ms,
    })?;
    let tail = if extended { format!("v2:{tail}") } else { tail };
    Ok(Some((row.material_revision, tail)))
}

fn verified<'a>(row: &'a rusqlite::Row<'_>, session: &str, id: &str) -> Option<(u64, &'a str)> {
    let revision = u64::try_from(row.get::<_, i64>(1).ok()?).ok()?;
    let tail = row.get_ref(2).ok()?.as_str().ok()?;
    let sum = row.get_ref(3).ok()?.as_blob().ok()?;
    (sum == stamp(session, id, revision, tail)).then_some((revision, tail))
}

// Prior markers contain only (usage, created, updated). Read the other
// header fields once without touching context_json.
fn legacy_child(
    stmt: &mut rusqlite::Statement<'_>,
    session: &str,
    id: &str,
    revision: u64,
    tail: &str,
) -> Result<Option<Child>, StoreError> {
    let Ok((usage, created, updated)) = serde_json::from_str::<(Option<String>, u64, u64)>(tail)
    else {
        return Ok(None);
    };
    let mut rows = stmt.query(params![
        session,
        id,
        crate::multi_agent_codec::to_i64(revision, "material_revision")?
    ])?;
    let Some(header) = rows.next()? else {
        return Ok(None);
    };
    let mut child: Child = decode_agent_row(header)?;
    if child
        .definition_json
        .as_deref()
        .is_none_or(|raw| parse_valid_definition(raw).is_err())
    {
        return Ok(None);
    }
    child.usage_json = usage;
    child.created_at_ms = created;
    child.updated_at_ms = updated;
    Ok(Some(child))
}

impl Writer {
    /// Return child summaries in creation order. A missing Context denotes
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
        schema::idle_agents::ensure_dependencies(&conn)?;
        let mut full = conn.prepare(&format!(
            "SELECT {SELECT_AGENT_COLS} FROM agents WHERE session_id=?1 AND agent_id=?2"
        ))?;
        let mut legacy = conn.prepare(
            "SELECT session_id,agent_id,name,preset_name,interaction,
                    definition_json,material_revision,NULL,'[]',NULL,0,0 FROM agents
             WHERE session_id=?1 AND agent_id=?2 AND agent_id<>session_id AND material_revision=?3",
        )?;
        let mut headers = conn.prepare(CHILD_HEADERS)?;
        let mut rows = headers.query([&self.id])?;
        let mut children = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if !has_pending(&id)
                && let Some((revision, tail)) = verified(row, &self.id, &id)
            {
                let extended = tail.strip_prefix("v2:");
                let has_dependencies = row.get::<_, bool>(4)?;
                if (extended.is_some() || !has_dependencies)
                    && let Ok(s) = serde_json::from_str::<Summary>(extended.unwrap_or(tail))
                {
                    children.push(Child {
                        session_id: self.id.clone(),
                        agent_id: id,
                        name: s.name,
                        deferred_media: s.media,
                        preset_name: s.preset,
                        interaction: s.interaction,
                        material_revision: revision,
                        usage_json: s.usage,
                        created_at_ms: s.created,
                        updated_at_ms: s.updated,
                        context_json: None,
                        definition_json: None,
                        history_index_json: "[]".into(),
                    });
                    continue;
                }
                if !has_dependencies
                    && let Some(child) = legacy_child(&mut legacy, &self.id, &id, revision, tail)?
                {
                    children.push(child);
                    continue;
                }
            }

            let mut full_rows = full.query(params![self.id, id])?;
            children.push(decode_agent_row(
                full_rows
                    .next()?
                    .ok_or(StoreError::NotFound(self.id.clone()))?,
            )?);
        }
        children.sort_unstable_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.agent_id.cmp(&b.agent_id))
        });
        Ok(children)
    }

    /// Read the authoritative definition, Context and history index at the selected revision.
    pub fn idle_materials(
        &self,
        agent: &str,
        revision: u64,
    ) -> Result<
        (
            causa::kernel::Context,
            SessionDefinition,
            Vec<HistoryRecordEntry>,
        ),
        StoreError,
    > {
        let (raw, definition, tail, sum, name, preset, interaction, history) = {
            let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
            conn.query_row(
                "SELECT context_json,definition_json,tail,checksum,name,preset_name,interaction,history_index_json
                 FROM agents JOIN plain_agents
                 USING(session_id,agent_id,material_revision)
                 WHERE session_id=?1 AND agent_id=?2 AND material_revision=?3",
                params![
                    self.id,
                    agent,
                    crate::multi_agent_codec::to_i64(revision, "material_revision")?
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| StoreError::InvalidDatabase("idle agent changed since reopen".into()))?
        };
        if sum != stamp(&self.id, agent, revision, &tail) {
            return Err(StoreError::InvalidDatabase(
                "invalid idle agent marker".into(),
            ));
        }
        // Listing metadata must not change how a child can be addressed or
        // whether it accepts follow-up work.
        let saved: Summary = serde_json::from_str(tail.strip_prefix("v2:").unwrap_or(&tail))?;
        if saved.name != name || saved.preset != preset || saved.interaction.as_str() != interaction
        {
            return Err(StoreError::InvalidDatabase(
                "idle agent metadata mismatch".into(),
            ));
        }
        let definition = parse_valid_definition(&definition)?;
        let context = tars_context::material::decode_stored(raw.as_bytes())
            .map_err(|e| StoreError::InvalidDatabase(format!("invalid idle agent context: {e}")))?;
        let history: Vec<HistoryRecordEntry> = serde_json::from_str(&history)?;
        crate::history::validate_index(&history)?;
        tars_context::material::validate_managed_references(&context, &history)
            .map_err(|err| StoreError::References(std::sync::Arc::new(err)))?;
        Ok((context, definition, history))
    }
}
