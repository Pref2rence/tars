//! Exclusive [`Writer`] root session snapshot commits and optimistic conflict resolution.

use crate::checkpoints::persist_checkpoints_in_tx;
use crate::codec::{
    read_session_fingerprint_fast, read_session_record, serialize_measured_record_columns,
    upsert_session_and_entry_agent, verify_committed_snapshot,
};
use crate::connection::{
    CommitResolution, PendingCommitFingerprint, RecordFingerprint, RecordMeasurement, Writer,
};
use crate::error::{CommitStage, StoreError};
use crate::history::{HistoryRecordEntry, Retained, cleanup_reopened, validate_index};
use crate::media::{load_managed_media_blobs_from_conn, persist_and_verify_media_in_tx};
use crate::multi_agent_codec::{mark_events_consumed_in_tx, validate_event_ownership};
use crate::record::{PreparedCommit, StoredSessionSnapshot, canonical_uuid};
use crate::schema::ImmediateTx;
use crate::types::NewCheckpointCommit;
use causa::kernel::Context;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, atomic::Ordering};
use tars_kernel::definition::SessionDefinition;

/// Pre-validated materials decoded once during cold child reopen media scanning.
///
/// `Ok(None)` indicates a valid idle child whose `plain_agents` summary was
/// persisted during reopen cleanup, allowing the coordinator to use `Slot::Stored`
/// without retaining the decoded `Context` in memory.
pub type DecodedChildMap = HashMap<
    String,
    Result<Option<(Context, SessionDefinition, Vec<HistoryRecordEntry>)>, Arc<StoreError>>,
>;

impl Writer {
    /// Read the latest saved session snapshot for this writer's session and seed
    /// the optimistic baseline when unset.
    pub fn read_latest(&self) -> Result<Option<StoredSessionSnapshot>, StoreError> {
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        let record = read_session_record(&conn, &self.id)?;
        if state.baseline.is_none() {
            state.baseline = Some(RecordFingerprint::of_opt(record.as_ref())?);
        }
        Ok(record)
    }

    /// Read all managed `media:sha256:*` blobs referenced by `record.context` and
    /// entry-agent `history_records`, failing closed if any blob is missing.
    pub fn load_managed_media_blobs(
        &self,
        record: &StoredSessionSnapshot,
    ) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        self.load_agent_managed_media_blobs(&self.id, &record.context, &record.history)
    }

    /// Read all managed `media:sha256:*` blobs referenced by one agent's `context`
    /// and `history_records`, failing closed if any blob is missing.
    pub fn load_agent_managed_media_blobs(
        &self,
        agent_id: &str,
        context: &Context,
        history: &[HistoryRecordEntry],
    ) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        canonical_uuid(agent_id)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        load_managed_media_blobs_from_conn(&conn, &self.id, agent_id, context, history)
    }

    /// Verify media for all agents before removing any orphaned rows. The
    /// caller holds the session writer throughout reopen. No SQLite write
    /// transaction is held during document decoding or blob verification.
    pub fn restore_session_media(
        &self,
        record: &StoredSessionSnapshot,
        children: &[crate::StoredAgentRow<Option<String>>],
        verify: impl FnMut(&str, Vec<(String, Vec<u8>)>, Vec<(String, usize)>) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        self.restore_session_media_and_children(record, children, |_| false, verify)
            .map(|_| ())
    }

    /// Like [`Self::restore_session_media`], returning already-validated materials
    /// (or validation failures) for cold child rows when `retain_decoded` is true
    /// or `plain_agents` could not be persisted, while dropping clean idle child
    /// materials once their `plain_agents` summary is ready.
    pub fn restore_session_media_and_children(
        &self,
        record: &StoredSessionSnapshot,
        children: &[crate::StoredAgentRow<Option<String>>],
        retain_decoded: impl Fn(&str) -> bool,
        mut verify: impl FnMut(
            &str,
            Vec<(String, Vec<u8>)>,
            Vec<(String, usize)>,
        ) -> Result<(), StoreError>,
    ) -> Result<DecodedChildMap, StoreError> {
        if record.conversation_id != self.id {
            return Err(StoreError::InvalidDatabase(
                "reopen session mismatch".into(),
            ));
        }
        let mut retained = Vec::new();
        let mut upgrades = Vec::new();
        let mut decoded_children: DecodedChildMap = HashMap::new();
        let mut scan =
            |agent_id: &str,
             context: &Context,
             history: Option<&[HistoryRecordEntry]>,
             child: Option<&crate::StoredAgentRow<Option<String>>>| {
                let entries = history.unwrap_or_default();
                validate_index(entries)?;
                canonical_uuid(agent_id)?;
                let crate::media::MediaScan {
                    archived,
                    verified,
                    blobs,
                    artifacts,
                    pending,
                } = {
                    let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
                    crate::media::scan_media(
                        &conn,
                        &self.id,
                        agent_id,
                        context,
                        entries,
                        Some(HashSet::new()),
                    )?
                };
                let child_marker = match (child, history, &artifacts) {
                    (Some(row), Some(records), Some(keys))
                        if records.is_empty() && keys.is_empty() =>
                    {
                        crate::idle_agents::summary(row)?
                    }
                    (Some(row), Some(_), Some(_)) => {
                        let mut sizes = archived.clone();
                        sizes.extend(blobs.iter().map(|(key, bytes)| (key.clone(), bytes.len())));
                        crate::idle_agents::encode_summary(row, Some(sizes))?
                    }
                    _ => None,
                };
                if !blobs.is_empty() || !archived.is_empty() {
                    verify(agent_id, blobs, archived)?;
                }
                let wrote_marker = child_marker.is_some();
                if let (Some(records), Some(artifacts)) = (history, artifacts) {
                    retained.push(Retained {
                        child_marker,
                        verified,
                        pending,
                        agent_id: agent_id.to_owned(),
                        records: records.iter().map(|r| r.record_id.clone()).collect(),
                        artifacts,
                    });
                }
                Ok::<_, StoreError>(wrote_marker)
            };
        for child in children {
            if child.session_id != self.id || child.agent_id == self.id {
                return Err(StoreError::InvalidDatabase("reopen child mismatch".into()));
            }
            // Old verified markers provide the tail but lack display metadata.
            // Upgrade only those rows without scanning their Context again.
            if child.context_json.is_none()
                && let Some((revision, tail)) = crate::idle_agents::summary(child)?
            {
                upgrades.push((child.agent_id.as_str(), revision, tail));
            }
            // Preserve best-effort child recovery. A failed decode cannot
            // establish that a history record or artifact is unreferenced, and
            // malformed definitions are skipped by the coordinator.
            if let Some(raw) = &child.context_json {
                let valid_def = child
                    .definition_json
                    .as_deref()
                    .and_then(|def_raw| crate::idle_agents::parse_valid_definition(def_raw).ok());
                match tars_context::material::decode_stored(raw.as_bytes()) {
                    Ok(ctx) => {
                        let Some(definition) = valid_def else {
                            let history = serde_json::from_str::<Vec<HistoryRecordEntry>>(
                                &child.history_index_json,
                            )
                            .ok();
                            scan(&child.agent_id, &ctx, history.as_deref(), Some(child))?;
                            continue;
                        };
                        let parsed_history = serde_json::from_str::<Vec<HistoryRecordEntry>>(
                            &child.history_index_json,
                        )
                        .map_err(StoreError::from)
                        .and_then(|entries| {
                            validate_index(&entries)?;
                            tars_context::material::validate_managed_references(&ctx, &entries)
                                .map_err(|err| StoreError::References(Arc::new(err)))?;
                            Ok(entries)
                        });
                        match parsed_history {
                            Ok(entries) => {
                                let wrote_marker =
                                    scan(&child.agent_id, &ctx, Some(&entries), Some(child))?;
                                let keep = !wrote_marker || retain_decoded(&child.agent_id);
                                decoded_children.insert(
                                    child.agent_id.clone(),
                                    Ok(keep.then_some((ctx, definition, entries))),
                                );
                            }
                            Err(err) => {
                                scan(&child.agent_id, &ctx, None, Some(child))?;
                                decoded_children.insert(child.agent_id.clone(), Err(Arc::new(err)));
                            }
                        }
                    }
                    Err(err) => {
                        if valid_def.is_some() {
                            decoded_children.insert(
                                child.agent_id.clone(),
                                Err(Arc::new(StoreError::InvalidDatabase(format!(
                                    "invalid child agent context: {err}"
                                )))),
                            );
                        }
                    }
                }
            }
        }
        scan(&self.id, &record.context, Some(&record.history), None)?;
        for child in children {
            if !child.deferred_media.is_empty() {
                verify(&child.agent_id, Vec::new(), child.deferred_media.clone())?;
            }
        }
        let (_state, conn) = self.lock_state_and_conn()?;
        cleanup_reopened(&conn, &self.id, retained, upgrades)?;
        Ok(decoded_children)
    }

    /// Commit `operation` without consumed inbox events, media blobs, or checkpoints.
    pub fn commit(&self, operation: &PreparedCommit) -> Result<StoredSessionSnapshot, StoreError> {
        self.commit_with_consumed_events(operation, &self.id, &[], &[])
    }

    /// Atomically commit `operation` and mark `delivered_ids` / `dropped_ids` consumed
    /// inside the exact same `BEGIN IMMEDIATE` transaction.
    pub fn commit_with_consumed_events(
        &self,
        operation: &PreparedCommit,
        target_agent_id: &str,
        delivered_ids: &[i64],
        dropped_ids: &[i64],
    ) -> Result<StoredSessionSnapshot, StoreError> {
        self.commit_with_consumed_events_and_media(
            operation,
            target_agent_id,
            delivered_ids,
            dropped_ids,
            &[],
        )
    }

    /// Atomically commit `operation`, mark `delivered_ids` / `dropped_ids` consumed,
    /// persist `media_blobs` into `artifacts`, and verify all managed media references
    /// in `operation.record.context` exist inside the exact same `BEGIN IMMEDIATE` transaction.
    pub fn commit_with_consumed_events_and_media(
        &self,
        operation: &PreparedCommit,
        target_agent_id: &str,
        delivered_ids: &[i64],
        dropped_ids: &[i64],
        media_blobs: &[(String, Arc<[u8]>)],
    ) -> Result<StoredSessionSnapshot, StoreError> {
        self.commit_with_consumed_events_media_and_checkpoints(
            operation,
            target_agent_id,
            delivered_ids,
            dropped_ids,
            media_blobs,
            &[],
        )
    }

    /// Atomically commit `operation`, consumed inbox events, `media_blobs`, and
    /// `checkpoints` inside the exact same `BEGIN IMMEDIATE` transaction.
    pub fn commit_with_consumed_events_media_and_checkpoints(
        &self,
        operation: &PreparedCommit,
        target_agent_id: &str,
        delivered_ids: &[i64],
        dropped_ids: &[i64],
        media_blobs: &[(String, Arc<[u8]>)],
        checkpoints: &[NewCheckpointCommit],
    ) -> Result<StoredSessionSnapshot, StoreError> {
        operation.validate(&self.id)?;
        canonical_uuid(target_agent_id)?;
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        if state.pending_admit.is_some() || state.pending_outbox.is_some() {
            return Err(StoreError::PendingCommit);
        }
        let expected_base = state.baseline.as_ref().and_then(Option::as_ref);
        let latest_read = match read_session_fingerprint_fast(
            &conn,
            &self.id,
            expected_base,
            &operation.record.last_commit_id,
        ) {
            Ok(res) => res,
            Err(error) => {
                // Keep the exact attempted operation even when the pre-write
                // read fails. A later confirmation can compare its known
                // baseline; a newly opened writer cannot infer this history.
                if state.pending.is_none()
                    && let Some(baseline) = &state.baseline
                    && baseline.as_ref().map(|fp| fp.revision) == operation.expected_revision
                    && let Ok(op_fp) = PendingCommitFingerprint::of(operation)
                {
                    state.pending = Some((op_fp, baseline.clone()));
                }
                return Err(error);
            }
        };
        let (latest_decoded, latest_fp) = match latest_read {
            Some((decoded, fp)) => (decoded, Some(fp)),
            None => (None, None),
        };
        if latest_fp
            .as_ref()
            .is_some_and(|fp| fp.last_commit_id == operation.record.last_commit_id)
        {
            let measured = RecordMeasurement::of(&operation.record)?;
            let op_fp =
                PendingCommitFingerprint::of_measured(operation.expected_revision, &measured);
            if latest_fp.as_ref() != Some(&op_fp.record) {
                return Err(StoreError::CommitIdentityConflict);
            }
            state.baseline = Some(latest_fp);
            state.pending = None;
            return Ok(latest_decoded.unwrap_or_else(|| operation.record.clone()));
        }
        drop(latest_decoded);
        if let Some((pending, _)) = &state.pending
            && pending.record.last_commit_id != operation.record.last_commit_id
        {
            if latest_fp.as_ref() == Some(&pending.record) {
                state.pending = None;
                state.baseline = Some(latest_fp.clone());
            } else {
                return Err(StoreError::PendingCommit);
            }
        }
        if let Some((pending, _)) = &state.pending
            && pending.record.last_commit_id == operation.record.last_commit_id
        {
            let measured = RecordMeasurement::of(&operation.record)?;
            let op_fp =
                PendingCommitFingerprint::of_measured(operation.expected_revision, &measured);
            if pending != &op_fp {
                return Err(StoreError::CommitIdentityConflict);
            }
            let baseline = state.baseline.get_or_insert_with(|| latest_fp.clone());
            let latest_rev = latest_fp.as_ref().map(|fp| fp.revision);
            if latest_fp != *baseline || latest_rev != operation.expected_revision {
                return Err(StoreError::Conflict {
                    expected: operation.expected_revision,
                    actual: latest_rev,
                });
            }
            return self.execute_measured_root_commit(
                &mut state,
                &conn,
                operation,
                &measured,
                op_fp,
                target_agent_id,
                delivered_ids,
                dropped_ids,
                media_blobs,
                checkpoints,
            );
        }
        let baseline = state.baseline.get_or_insert_with(|| latest_fp.clone());
        let latest_rev = latest_fp.as_ref().map(|fp| fp.revision);
        if latest_fp != *baseline || latest_rev != operation.expected_revision {
            return Err(StoreError::Conflict {
                expected: operation.expected_revision,
                actual: latest_rev,
            });
        }
        let measured = RecordMeasurement::of(&operation.record)?;
        let op_fp = PendingCommitFingerprint::of_measured(operation.expected_revision, &measured);
        if state.pending.is_none() {
            state.pending = Some((op_fp.clone(), latest_fp));
        }
        self.execute_measured_root_commit(
            &mut state,
            &conn,
            operation,
            &measured,
            op_fp,
            target_agent_id,
            delivered_ids,
            dropped_ids,
            media_blobs,
            checkpoints,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_measured_root_commit(
        &self,
        state: &mut crate::connection::WriterState,
        conn: &rusqlite::Connection,
        operation: &PreparedCommit,
        measured: &RecordMeasurement<'_>,
        op_fp: PendingCommitFingerprint,
        target_agent_id: &str,
        delivered_ids: &[i64],
        dropped_ids: &[i64],
        media_blobs: &[(String, Arc<[u8]>)],
        checkpoints: &[NewCheckpointCommit],
    ) -> Result<StoredSessionSnapshot, StoreError> {
        self.hit(CommitStage::Serialize)?;
        self.counters
            .serialization_count
            .fetch_add(1, Ordering::Relaxed);
        let serialized = serialize_measured_record_columns(measured.columns())?;
        let updated_at_ms_i64 = i64::try_from(operation.record.updated_at_ms)
            .map_err(|_| StoreError::InvalidDatabase("updated_at_ms overflows i64".into()))?;

        self.hit(CommitStage::Write)?;
        let tx = ImmediateTx::begin(conn)?;
        for &event_id in delivered_ids {
            validate_event_ownership(conn, &self.id, event_id, Some(target_agent_id))?;
        }
        for &event_id in dropped_ids {
            validate_event_ownership(conn, &self.id, event_id, Some(target_agent_id))?;
        }
        upsert_session_and_entry_agent(conn, &operation.record, serialized)?;
        persist_and_verify_media_in_tx(
            conn,
            &self.id,
            &self.id,
            &operation.record.context,
            media_blobs,
        )?;
        persist_checkpoints_in_tx(conn, &self.id, &self.id, checkpoints)?;
        mark_events_consumed_in_tx(
            conn,
            &self.id,
            delivered_ids,
            dropped_ids,
            updated_at_ms_i64,
        )?;
        self.record_write_bytes(serialized.total_bytes);

        self.hit(CommitStage::Sync)?;
        self.hit(CommitStage::Replace)?;
        tx.commit()?;

        self.hit(CommitStage::Confirm)?;
        verify_committed_snapshot(conn, &self.id, &operation.record, serialized)?;

        self.hit(CommitStage::Reply)?;
        state.baseline = Some(Some(op_fp.record));
        state.pending = None;
        Ok(operation.record.clone())
    }

    /// Resolve whether a previously interrupted root commit was applied in SQLite.
    pub fn resolve_commit(
        &self,
        operation: &PreparedCommit,
    ) -> Result<CommitResolution, StoreError> {
        operation.validate(&self.id)?;
        let op_fp = PendingCommitFingerprint::of(operation)?;
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        if state.pending_admit.is_some() || state.pending_outbox.is_some() {
            return Err(StoreError::PendingCommit);
        }
        let latest = read_session_record(&conn, &self.id)?;
        let latest_fp = RecordFingerprint::of_opt(latest.as_ref())?;
        if latest_fp
            .as_ref()
            .is_some_and(|fp| fp.last_commit_id == op_fp.record.last_commit_id)
        {
            if latest_fp.as_ref() != Some(&op_fp.record) {
                return Err(StoreError::CommitIdentityConflict);
            }
            state.baseline = Some(latest_fp);
            state.pending = None;
            return Ok(CommitResolution::Applied(Box::new(
                latest.expect("matched latest"),
            )));
        }
        drop(latest);
        let Some((pending, baseline)) = &state.pending else {
            return Err(StoreError::ConfirmationUnknown);
        };
        if pending != &op_fp {
            return Err(
                if pending.record.last_commit_id == op_fp.record.last_commit_id {
                    StoreError::CommitIdentityConflict
                } else {
                    StoreError::PendingCommit
                },
            );
        }
        if latest_fp == *baseline {
            return Ok(CommitResolution::NotApplied);
        }
        Err(StoreError::Conflict {
            expected: operation.expected_revision,
            actual: latest_fp.as_ref().map(|fp| fp.revision),
        })
    }
}
