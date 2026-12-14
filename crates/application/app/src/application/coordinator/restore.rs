//! Reopen validates and summarizes history without retaining the operation graph.
use super::fingerprint::{parse_error_from_outcome_json, parse_spawn_mcp_inherited};
use super::state::{OperationOutput, OperationRecord, OperationRuntime, SessionCoordinator};
use super::types::CoordinatorError;
use crate::application::saving;
use crate::store::{StoreError, StoredOperationRow, Writer};
use std::collections::{HashMap, HashSet};

/// Resolve whether `agent_id` inherited workspace MCP trust along its persisted
/// `spawn` parent chain, independent of `(created_at_ms, agent_id)` sort order.
pub(super) fn resolve_include_workspace<'a>(
    agent_id: &'a str,
    entry_agent_id: &str,
    valid_agents: &HashSet<String>,
    by_agent: &'a HashMap<String, AgentHistory>,
    memo: &mut HashMap<String, bool>,
    visiting: &mut HashSet<&'a str>,
) -> bool {
    if agent_id == entry_agent_id {
        return true;
    }
    if !valid_agents.contains(agent_id) {
        return false;
    }
    if let Some(&cached) = memo.get(agent_id) {
        return cached;
    }
    if !visiting.insert(agent_id) {
        return false;
    }
    let resolved = match by_agent.get(agent_id).and_then(|hist| hist.spawn.as_ref()) {
        Some((Some(parent_id), true)) => resolve_include_workspace(
            parent_id,
            entry_agent_id,
            valid_agents,
            by_agent,
            memo,
            visiting,
        ),
        _ => false,
    };
    visiting.remove(agent_id);
    memo.insert(agent_id.to_owned(), resolved);
    resolved
}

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

impl RestoredOperations {
    pub(in crate::application) fn load(writer: &Writer) -> Result<Self, StoreError> {
        let mut indexes = Self::default();
        writer.operation_history(
            |input, parent| {
                let (caller, inherited) = parse_spawn_mcp_inherited(input)?;
                Some((caller.or_else(|| parent.map(str::to_owned)), inherited))
            },
            |agent, count, max_depth, spawn| {
                indexes.has_operation_history = true;
                indexes.by_agent.insert(
                    agent,
                    AgentHistory {
                        count,
                        max_depth,
                        spawn,
                    },
                );
            },
        )?;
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

impl SessionCoordinator {
    // Only the per-child gate spans SQLite and decoding. A failed load leaves
    // the descriptor and builder in place so another request can retry.
    pub(super) fn load_idle(&self, id: &str) -> Result<(), crate::application::ApplicationError> {
        use crate::application::{ApplicationError, Lifecycle};
        let stored = {
            let state = self.state.lock().expect("coord lock");
            if let Some(err) = state.agents.corrupt(id) {
                return Err(ApplicationError::Store(err));
            }
            state.agents.stored(id)
        };
        let Some((gate, revision)) = stored else {
            return Ok(());
        };
        let _loading = gate.lock().expect("child load gate");
        {
            let state = self.state.lock().expect("coord lock");
            if let Some(err) = state.agents.corrupt(id) {
                return Err(ApplicationError::Store(err));
            }
            if state.agents.stored(id).is_none() {
                return Ok(());
            }
        }
        let entry = self.entry.upgrade().ok_or(ApplicationError::InstanceGone)?;
        let writer = entry
            .lock()
            .writer
            .clone()
            .ok_or(ApplicationError::Closed)?;
        let materials = writer.idle_materials(id, revision)?;
        let state = entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        self.state
            .lock()
            .expect("coord lock")
            .agents
            .install(id, materials);
        Ok(())
    }

    pub(super) async fn load_idle_for_admission(
        self: &std::sync::Arc<Self>,
        id: &str,
    ) -> Result<(), CoordinatorError> {
        {
            let state = self.state.lock().expect("coord lock");
            if let Some(err) = state.agents.corrupt(id) {
                return Err(CoordinatorError::Store(err));
            }
            if state.agents.stored(id).is_none() {
                return Ok(());
            }
        }
        let coord = self.clone();
        let id = id.to_owned();
        saving::io_semaphore(&self.entry_io_or_host(), move || coord.load_idle(&id)).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::tests::support::definition;
    use crate::store::{PreparedCommit, SavedSessionRecord, SessionStore};
    use causa::kernel::Context;
    use rusqlite::params;
    use uuid::Uuid;

    #[test]
    fn cached_totals_still_resolve_latest_valid_spawn_from_original_input() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionStore::new(root.path().into());
        let id = Uuid::now_v7().to_string();
        let writer = store.acquire_writer(&id).unwrap();
        let record = SavedSessionRecord::new(
            id.clone(),
            Uuid::now_v7().to_string(),
            None,
            definition(),
            Context::new(),
            None,
            None,
            1_000,
        )
        .unwrap();
        writer
            .commit(&PreparedCommit::new(None, record).unwrap())
            .unwrap();
        let conn = crate::store::schema::open_read_write(store.db_path()).unwrap();
        let add = |time: i64, depth: i64, input: &str| {
            conn.execute(
                "INSERT INTO operations(operation_id,session_id,target_agent_id,parent_agent_id,
                 execution_mode,on_parent_complete,depth,status,input_json,created_at_ms)
                 VALUES(?1,?2,?2,'fallback','sync','continue',?3,'completed',?4,?5)",
                params![Uuid::now_v7().to_string(), id, depth, input, time],
            )
            .unwrap();
        };
        let load = || {
            writer.reconcile_on_reopen(2000).unwrap();
            RestoredOperations::load(&writer)
                .unwrap()
                .by_agent
                .remove(&id)
                .unwrap()
        };
        add(
            1,
            1,
            r#"{"kind":"spawn_agent","caller_agent_id":"original","narrowing":{"mcp_server_ids":null}}"#,
        );
        add(4, 4, r#"{"kind":"message_agent","prompt":"spawn_agent"}"#);
        add(3, 1, "invalid spawn_agent");
        assert_eq!(load().spawn, Some((Some("original".into()), true)));
        // An out-of-order insertion can supersede the previous spawn, even
        // with an escaped discriminator and no caller in its input.
        add(
            2,
            2,
            r#"{"kind":"spawn_\u0061gent","narrowing":{"mcp_server_ids":[]}}"#,
        );
        for _ in 0..2 {
            let history = load();
            assert_eq!((history.count, history.max_depth), (4, 4));
            assert_eq!(history.spawn, Some((Some("fallback".into()), false)));
        }
    }
}
