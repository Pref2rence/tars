//! Reopen validates and summarizes history without retaining the operation graph.
use super::fingerprint::{parse_error_from_outcome_json, parse_spawn_mcp_inherited};
use super::state::{OperationOutput, OperationRecord, OperationRuntime, SessionCoordinator};
use super::types::CoordinatorError;
use crate::application::saving;
use crate::store::{SessionStore, StoreError, StoredOperationRow};
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::application) struct RestoredOperations {
    pub(super) by_agent: HashMap<String, AgentHistory>,
    pub(super) has_operation_history: bool,
}

#[derive(Default)]
pub(super) struct AgentHistory {
    pub(super) count: usize,
    pub(super) max_depth: u32,
    pub(super) spawn: Option<(Option<String>, bool)>,
}

impl AgentHistory {
    fn observe(&mut self, depth: u32, input: &str, parent: Option<&str>) {
        self.count += 1;
        self.max_depth = self.max_depth.max(depth);
        // Newest first. A valid spawn with explicit narrowing also ends the search.
        if self.spawn.is_none()
            && let Some((caller, inherited)) = parse_spawn_mcp_inherited(input)
        {
            self.spawn = Some((caller.or_else(|| parent.map(str::to_owned)), inherited));
        }
    }
}

impl RestoredOperations {
    pub(in crate::application) fn load(store: &SessionStore, id: &str) -> Result<Self, StoreError> {
        let mut indexes = Self::default();
        store.visit_operations_for_reopen(id, |row| {
            indexes.has_operation_history = true;
            indexes
                .by_agent
                .entry(row.target_agent_id)
                .or_default()
                .observe(row.depth, &row.input_json, row.parent_agent_id.as_deref());
        })?;
        Ok(indexes)
    }
}

impl OperationRecord {
    fn restored(row: StoredOperationRow) -> Self {
        let error = parse_error_from_outcome_json(row.outcome_json.as_deref());
        Self {
            operation_id: row.operation_id,
            target_agent_id: row.target_agent_id,
            parent_operation_id: row.parent_operation_id,
            parent_agent_id: row.parent_agent_id,
            root_turn_id: None,
            dedup_fingerprint: row.dedup_fingerprint,
            execution_mode: row.execution_mode,
            on_parent_complete: row.on_parent_complete,
            depth: row.depth,
            status: row.status,
            output: if row.status.is_terminal() {
                OperationOutput::Stored
            } else {
                OperationOutput::Resident(row.result_text)
            },
            error,
            finished_at_ms: row.finished_at_ms,
            runtime: OperationRuntime::restore(row.status),
            suppress_wake: false,
        }
    }
}

impl SessionCoordinator {
    // Admission needs the caller chain for cycle/depth checks and at most one
    // matching child for replay. A source key is scoped to its exact parent.
    pub(super) async fn load_for_admission(
        &self,
        caller: Option<&str>,
        source: Option<&str>,
    ) -> Result<(), CoordinatorError> {
        if !self.has_operation_history {
            return Ok(());
        }
        let parent = caller.map(str::to_owned);
        let (need_chain, key) = {
            let state = self.state.lock().expect("coord lock");
            let current = caller.and_then(|id| state.operations.get(id));
            // A parent admitted since reopen cannot have historical children.
            if current.is_some_and(|op| matches!(op.output, OperationOutput::Resident(_))) {
                return Ok(());
            }
            let need_chain = caller.is_some() && current.is_none();
            let key = source.map(str::to_owned).filter(|key| {
                !state
                    .dedup_index
                    .contains_key(&(parent.clone(), key.clone()))
            });
            (need_chain, key)
        };
        if !need_chain && key.is_none() {
            return Ok(());
        }
        let Some(store) = self.host.store.clone() else {
            return Ok(());
        };
        let session = self.session_id.clone();
        let (chain, replay) = saving::io_semaphore(&self.entry_io_or_host(), move || {
            let chain = match parent.as_deref() {
                Some(id) if need_chain => store.read_operation_lineage(&session, id)?,
                _ => Vec::new(),
            };
            let replay = match key {
                Some(key) => store.read_operation_by_source(&session, parent.as_deref(), &key)?,
                None => None,
            };
            Ok::<_, StoreError>((chain, replay))
        })
        .await?;
        self.cache_history(chain, replay);
        Ok(())
    }

    // Include finished descendants: their pending notifications must also
    // be suppressed, even when none of them has been replayed since reopen.
    pub(super) async fn load_for_cancel(&self, id: &str) -> Result<(), CoordinatorError> {
        if !self.has_operation_history {
            return Ok(());
        }
        if self
            .state
            .lock()
            .expect("coord lock")
            .operations
            .get(id)
            .is_some_and(|op| matches!(op.output, OperationOutput::Resident(_)))
        {
            return Ok(());
        }
        let Some(store) = self.host.store.clone() else {
            return Ok(());
        };
        let session = self.session_id.clone();
        let id = id.to_owned();
        let rows = saving::io_semaphore(&self.entry_io_or_host(), move || {
            store.read_operation_branch(&session, &id)
        })
        .await?;
        self.cache_history(rows, None);
        Ok(())
    }

    fn cache_history(&self, rows: Vec<StoredOperationRow>, replay: Option<StoredOperationRow>) {
        let mut state = self.state.lock().expect("coord lock");
        if let Some(row) = replay.as_ref().filter(|row| row.status.is_terminal())
            && let Some(source) = &row.source_block_id
        {
            state
                .dedup_index
                .entry((row.parent_operation_id.clone(), source.clone()))
                .or_insert_with(|| row.operation_id.clone());
        }
        // A concurrent save or SaveBlocked outcome always wins over SQLite.
        for row in rows
            .into_iter()
            .chain(replay)
            .filter(|row| row.status.is_terminal())
        {
            state
                .operations
                .entry(row.operation_id.clone())
                .or_insert_with(|| OperationRecord::restored(row));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AgentHistory;

    #[test]
    fn newest_valid_spawn_controls_inheritance_but_every_row_counts() {
        let mut history = AgentHistory::default();
        history.observe(
            4,
            r#"{"kind":"message_agent","prompt":"spawn_agent"}"#,
            None,
        );
        history.observe(1, "invalid spawn_agent", None);
        history.observe(
            2,
            r#"{"kind":"spawn_\u0061gent","narrowing":{"mcp_server_ids":[]}}"#,
            Some("new"),
        );
        history.observe(
            3,
            r#"{"kind":"spawn_agent","caller_agent_id":"old","narrowing":{"mcp_server_ids":null}}"#,
            None,
        );
        assert_eq!(history.spawn, Some((Some("new".into()), false)));
        assert_eq!(history.count, 4);
        assert_eq!(history.max_depth, 4);
    }

    #[test]
    fn messages_do_not_hide_inherited_spawn_or_override_its_caller() {
        let mut history = AgentHistory::default();
        history.observe(1, r#"{"kind":"message_agent"}"#, None);
        history.observe(
            1,
            r#"{"kind":"spawn_agent","caller_agent_id":"caller","narrowing":{"mcp_server_ids":null}}"#,
            Some("fallback"),
        );
        assert_eq!(history.spawn, Some((Some("caller".into()), true)));
    }
}
