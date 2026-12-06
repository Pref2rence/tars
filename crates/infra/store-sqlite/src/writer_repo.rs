//! Exclusive [`Writer`] root session snapshot commits and optimistic conflict resolution.

use crate::checkpoints::persist_checkpoints_in_tx;
use crate::codec::{
    read_session_record, revision, serialize_record_columns, upsert_session_and_entry_agent,
};
use crate::connection::{CommitResolution, Writer};
use crate::error::{CommitStage, StoreError};
use crate::history::HistoryRecordEntry;
use crate::media::{load_managed_media_blobs_from_conn, persist_and_verify_media_in_tx};
use crate::multi_agent_codec::{mark_events_consumed_in_tx, validate_event_ownership};
use crate::record::{PreparedCommit, SavedSessionRecord, canonical_uuid};
use crate::schema::ImmediateTx;
use crate::types::NewCheckpointCommit;
use causa::kernel::Context;
use std::sync::{Arc, atomic::Ordering};

impl Writer {
    /// Read the latest saved session snapshot for this writer's session and seed
    /// the optimistic baseline when unset.
    pub fn read_latest(&self) -> Result<Option<SavedSessionRecord>, StoreError> {
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        let record = read_session_record(&conn, &self.id)?;
        if state.baseline.is_none() {
            state.baseline = Some(self.clone_snapshot(&record));
        }
        Ok(record)
    }

    /// Read all managed `media:sha256:*` blobs referenced by `record.context` and
    /// entry-agent `history_records`, failing closed if any blob is missing.
    pub fn load_managed_media_blobs(
        &self,
        record: &SavedSessionRecord,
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

    /// Commit `operation` without consumed inbox events, media blobs, or checkpoints.
    pub fn commit(&self, operation: &PreparedCommit) -> Result<SavedSessionRecord, StoreError> {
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
    ) -> Result<SavedSessionRecord, StoreError> {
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
    ) -> Result<SavedSessionRecord, StoreError> {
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
    ) -> Result<SavedSessionRecord, StoreError> {
        operation.validate(&self.id)?;
        canonical_uuid(target_agent_id)?;
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        if state.pending_admit.is_some() || state.pending_outbox.is_some() {
            return Err(StoreError::PendingCommit);
        }
        let latest = match read_session_record(&conn, &self.id) {
            Ok(latest) => latest,
            Err(error) => {
                // Keep the exact attempted operation even when the pre-write
                // read fails. A later confirmation can compare its known
                // baseline; a newly opened writer cannot infer this history.
                if state.pending.is_none()
                    && let Some(baseline) = &state.baseline
                    && revision(baseline) == operation.expected_revision
                {
                    state.pending = Some((
                        PreparedCommit {
                            expected_revision: operation.expected_revision,
                            record: self.clone_record(&operation.record),
                        },
                        self.clone_snapshot(baseline),
                    ));
                }
                return Err(error);
            }
        };
        if let Some(current) = &latest
            && current.last_commit_id == operation.record.last_commit_id
        {
            if current != &operation.record {
                return Err(StoreError::CommitIdentityConflict);
            }
            state.baseline = Some(self.clone_snapshot(&latest));
            state.pending = None;
            return Ok(self.clone_record(current));
        }
        if let Some((pending, _)) = &state.pending {
            if pending.record.last_commit_id == operation.record.last_commit_id {
                if pending != operation {
                    return Err(StoreError::CommitIdentityConflict);
                }
            } else if latest.as_ref() == Some(&pending.record) {
                state.pending = None;
                state.baseline = Some(self.clone_snapshot(&latest));
            } else {
                return Err(StoreError::PendingCommit);
            }
        }
        let baseline = state
            .baseline
            .get_or_insert_with(|| self.clone_snapshot(&latest));
        if latest != *baseline || revision(&latest) != operation.expected_revision {
            return Err(StoreError::Conflict {
                expected: operation.expected_revision,
                actual: revision(&latest),
            });
        }
        if state.pending.is_none() {
            state.pending = Some((
                PreparedCommit {
                    expected_revision: operation.expected_revision,
                    record: self.clone_record(&operation.record),
                },
                latest,
            ));
        }

        self.hit(CommitStage::Serialize)?;
        self.counters
            .serialization_count
            .fetch_add(1, Ordering::Relaxed);
        let serialized = serialize_record_columns(&operation.record)?;
        let updated_at_ms_i64 = i64::try_from(operation.record.updated_at_ms)
            .map_err(|_| StoreError::InvalidDatabase("updated_at_ms overflows i64".into()))?;

        self.hit(CommitStage::Write)?;
        let tx = ImmediateTx::begin(&conn)?;
        for &event_id in delivered_ids {
            validate_event_ownership(&conn, &self.id, event_id, Some(target_agent_id))?;
        }
        for &event_id in dropped_ids {
            validate_event_ownership(&conn, &self.id, event_id, Some(target_agent_id))?;
        }
        upsert_session_and_entry_agent(&conn, &operation.record, &serialized)?;
        persist_and_verify_media_in_tx(
            &conn,
            &self.id,
            &self.id,
            &operation.record.context,
            media_blobs,
        )?;
        persist_checkpoints_in_tx(&conn, &self.id, &self.id, checkpoints)?;
        mark_events_consumed_in_tx(
            &conn,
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
        let confirmed = read_session_record(&conn, &self.id)?;
        if confirmed.as_ref() != Some(&operation.record) {
            return Err(StoreError::ConfirmationUnknown);
        }

        self.hit(CommitStage::Reply)?;
        state.baseline = Some(confirmed);
        state.pending = None;
        Ok(self.clone_record(&operation.record))
    }

    /// Resolve whether a previously interrupted root commit was applied in SQLite.
    pub fn resolve_commit(
        &self,
        operation: &PreparedCommit,
    ) -> Result<CommitResolution, StoreError> {
        operation.validate(&self.id)?;
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let conn = self.conn.lock().map_err(|_| StoreError::Poisoned)?;
        if state.pending_admit.is_some() || state.pending_outbox.is_some() {
            return Err(StoreError::PendingCommit);
        }
        let latest = read_session_record(&conn, &self.id)?;
        if let Some(current) = &latest
            && current.last_commit_id == operation.record.last_commit_id
        {
            if current != &operation.record {
                return Err(StoreError::CommitIdentityConflict);
            }
            state.baseline = Some(self.clone_snapshot(&latest));
            state.pending = None;
            return Ok(CommitResolution::Applied(Box::new(
                self.clone_record(current),
            )));
        }
        let Some((pending, baseline)) = &state.pending else {
            return Err(StoreError::ConfirmationUnknown);
        };
        if pending != operation {
            return Err(
                if pending.record.last_commit_id == operation.record.last_commit_id {
                    StoreError::CommitIdentityConflict
                } else {
                    StoreError::PendingCommit
                },
            );
        }
        if latest == *baseline {
            return Ok(CommitResolution::NotApplied);
        }
        Err(StoreError::Conflict {
            expected: operation.expected_revision,
            actual: revision(&latest),
        })
    }
}
