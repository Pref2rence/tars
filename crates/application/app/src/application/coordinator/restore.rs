//! Fold the SQLite snapshot directly into coordinator indexes. No operation
//! rows are retained alongside the indexes during media and session assembly.
use super::fingerprint::{parse_error_from_outcome_json, parse_spawn_mcp_inherited};
use super::state::{OperationOutput, OperationRecord, OperationRuntime};
use crate::store::{SessionStore, StoreError, StoredOperationRow};
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::application) struct RestoredOperations {
    pub(super) op_count_by_agent: HashMap<String, usize>,
    pub(super) max_depth_by_agent: HashMap<String, u32>,
    pub(super) spawn_mcp_inheritance: HashMap<String, (Option<String>, bool)>,
    pub(super) operations: HashMap<String, OperationRecord>,
    pub(super) dedup_index: HashMap<(Option<String>, String), String>,
}

impl RestoredOperations {
    pub(in crate::application) fn load(store: &SessionStore, id: &str) -> Result<Self, StoreError> {
        let mut indexes = Self::default();
        store.visit_operations_for_reopen(id, |row| indexes.insert(row))?;
        Ok(indexes)
    }

    fn insert(&mut self, row: StoredOperationRow) {
        *self
            .op_count_by_agent
            .entry(row.target_agent_id.clone())
            .or_insert(0) += 1;
        let max_depth = self
            .max_depth_by_agent
            .entry(row.target_agent_id.clone())
            .or_insert(1);
        *max_depth = (*max_depth).max(row.depth);
        if let Some((caller_id, inherited)) = parse_spawn_mcp_inherited(&row.input_json) {
            self.spawn_mcp_inheritance.insert(
                row.target_agent_id.clone(),
                (caller_id.or_else(|| row.parent_agent_id.clone()), inherited),
            );
        }

        if let Some(source_block_id) = row.source_block_id {
            self.dedup_index.insert(
                (row.parent_operation_id.clone(), source_block_id),
                row.operation_id.clone(),
            );
        }
        let error = parse_error_from_outcome_json(row.outcome_json.as_deref());
        let record = OperationRecord {
            operation_id: row.operation_id.clone(),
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
        };
        self.operations.insert(row.operation_id, record);
    }
}
