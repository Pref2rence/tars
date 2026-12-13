//! Fold the SQLite snapshot directly into coordinator indexes. No operation
//! rows are retained alongside the indexes during media and session assembly.
use super::fingerprint::{parse_error_from_outcome_json, parse_spawn_mcp_inherited};
use super::state::{OperationOutput, OperationRecord, OperationRuntime, SessionCoordinator};
use super::types::CoordinatorError;
use crate::application::saving;
use crate::store::{SessionStore, StoreError, StoredOperationRow};
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::application) struct RestoredOperations {
    pub(super) by_agent: HashMap<String, AgentHistory>,
    pub(super) cold_roots: bool,
    pub(super) operations: HashMap<String, OperationRecord>,
    pub(super) dedup_index: HashMap<(Option<String>, String), String>,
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
        store.visit_operations_for_reopen(id, |row, children| indexes.insert(row, children))?;
        Ok(indexes)
    }

    fn insert(&mut self, mut row: StoredOperationRow, children: bool) {
        self.by_agent
            .entry(row.target_agent_id.clone())
            .or_default()
            .observe(row.depth, &row.input_json, row.parent_agent_id.as_deref());

        // Keep the entire linked graph for cycle checks and cancellation. Isolated
        // terminal roots need only the per-agent summaries until first use.
        if row.status.is_terminal() && row.parent_operation_id.is_none() && !children {
            self.cold_roots = true;
            return;
        }
        // Root source keys may repeat (NULL parent). Resolve all of them in
        // database order so a resident linked root cannot shadow a later one.
        if row.parent_operation_id.is_none() && row.source_block_id.is_some() {
            self.cold_roots = true;
        }
        if row.parent_operation_id.is_some()
            && let Some(source_block_id) = row.source_block_id.take()
        {
            self.dedup_index.insert(
                (row.parent_operation_id.clone(), source_block_id),
                row.operation_id.clone(),
            );
        }
        self.operations
            .insert(row.operation_id.clone(), OperationRecord::restored(row));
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
    // Resolve a cold root before entering admission/cancellation critical sections.
    // Never replace an operation that settled in memory while SQLite was reading.
    pub(super) async fn load_root(
        &self,
        id: Option<&str>,
        source: Option<&str>,
    ) -> Result<(), CoordinatorError> {
        let source = source.filter(|_| id.is_none());
        if !self.cold_roots || (id.is_none() && source.is_none()) {
            return Ok(());
        }
        {
            let state = self.state.lock().expect("coord lock");
            if id.is_some_and(|id| state.operations.contains_key(id))
                || source.is_some_and(|key| state.dedup_index.contains_key(&(None, key.to_owned())))
            {
                return Ok(());
            }
        }
        let Some(store) = self.host.store.clone() else {
            return Ok(());
        };
        let session = self.session_id.clone();
        let id = id.map(str::to_owned);
        let key = source.map(str::to_owned);
        let row = saving::io_semaphore(&self.entry_io_or_host(), move || match id {
            Some(id) => store.read_root_operation_metadata(&session, &id),
            None => store.read_root_operation_by_source(&session, key.as_deref().expect("source")),
        })
        .await?;
        if let Some(row) = row.filter(|r| r.status.is_terminal()) {
            let mut state = self.state.lock().expect("coord lock");
            if let Some(source) = source {
                state
                    .dedup_index
                    .entry((None, source.to_owned()))
                    .or_insert_with(|| row.operation_id.clone());
            }
            state
                .operations
                .entry(row.operation_id.clone())
                .or_insert_with(|| OperationRecord::restored(row));
        }
        Ok(())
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
