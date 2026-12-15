use super::super::entry::{CheckpointRecord, State};
use super::super::managed::ManagedSession;
use super::super::saving;
use super::super::types::ApplicationError;
use super::capture::load_checkpoints_from_stored;
use std::sync::Arc;
use tars_store_sqlite::Writer;

/// Saved turns from earlier opens only. Bounding the query avoids duplicating
/// turns in the in-memory suffix when a concurrent save commits them.
pub(super) struct Prefix {
    writer: Arc<Writer>,
    through: u64,
    agent: String,
}

impl Prefix {
    pub(super) fn snapshot(
        session: &ManagedSession,
        state: &State,
    ) -> Result<Option<Self>, ApplicationError> {
        let Some(through) = state.checkpoint_prefix_end else {
            return Ok(None);
        };
        Ok(Some(Self {
            writer: state.writer.clone().ok_or(ApplicationError::InstanceGone)?,
            through,
            agent: session.entry.target.conversation_id.as_str().to_owned(),
        }))
    }

    pub(super) fn page(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<CheckpointRecord>, bool), ApplicationError> {
        let (mut rows, more) =
            self.writer
                .checkpoint_page(&self.agent, self.through, offset, limit)?;
        // The stable chronological conversion preserves input order for ties.
        rows.reverse();
        Ok((load_checkpoints_from_stored(rows), more))
    }

    pub(super) fn load(
        &self,
        target: Option<&str>,
    ) -> Result<Vec<CheckpointRecord>, ApplicationError> {
        let from = match target {
            None => 0,
            Some(id) => {
                let Some(turn) = self.writer.checkpoint_turn(&self.agent, id)? else {
                    return Ok(Vec::new());
                };
                turn
            }
        };
        Ok(load_checkpoints_from_stored(
            self.writer
                .checkpoints_in_range(&self.agent, from, self.through)?,
        ))
    }
}

impl ManagedSession {
    /// Resolve CLI turn and prefix selectors without fetching any file details.
    pub async fn checkpoint_keys(&self) -> Result<Vec<(String, u64)>, ApplicationError> {
        let (prefix, mut keys) = {
            let state = self.entry.lock();
            self.entry.new_mutation(&state)?;
            (
                Prefix::snapshot(self, &state)?,
                state
                    .checkpoints
                    .iter()
                    .rev()
                    .map(|cp| (cp.checkpoint_id.clone(), cp.turn_seq))
                    .collect::<Vec<_>>(),
            )
        };
        if let Some(prefix) = prefix {
            keys.extend(
                saving::io_semaphore(&self.entry.io, move || {
                    prefix.writer.checkpoint_keys(&prefix.agent, prefix.through)
                })
                .await?,
            );
        }
        Ok(keys)
    }
}
