//! Only the exclusive reopen path may reuse verification of archived images.

use crate::error::StoreError;
use causa::kernel::BlockId;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::{io, sync::Arc};
use tars_context::material::MaterialError;
use tars_context::media::{MAX_IMAGE_BYTES, verify_managed_blob};

pub(crate) fn missing_media_error(block_id: BlockId, reference: &str) -> StoreError {
    StoreError::References(Arc::new(MaterialError::ReferenceUnavailable {
        block_id,
        source: io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing managed media blob {reference}"),
        ),
    }))
}

// Change the version when the managed media validation contract changes.
// The reference itself includes the image's SHA-256.
fn stamp(session: &str, agent: &str, key: &str, size: usize) -> [u8; 32] {
    Sha256::digest(format!("verified-media-v1/{session}/{agent}/{key}/{size}")).into()
}

#[derive(Default)]
pub(crate) struct Verified(Vec<(String, usize)>);

impl Verified {
    pub(crate) fn check(
        &mut self,
        conn: &Connection,
        session: &str,
        agent: &str,
        key: &str,
        block: BlockId,
    ) -> Result<usize, StoreError> {
        let mut query = conn.prepare(
            "SELECT size, checksum FROM verified_media JOIN artifacts USING(session_id,agent_id,artifact_id)
             WHERE session_id=?1 AND agent_id=?2 AND artifact_id=?3")?;
        let mut rows = query.query(params![session, agent, key])?;
        if let Some(row) = rows.next()?
            && let Ok(raw) = row.get::<_, i64>(0)
            && let Ok(size) = usize::try_from(raw)
            && let Ok(saved) = row.get_ref(1)?.as_blob()
            && (1..=MAX_IMAGE_BYTES).contains(&size)
            && saved == stamp(session, agent, key, size)
        {
            return Ok(size);
        }
        let mut read = conn.prepare(
            "SELECT CAST(content AS BLOB) FROM artifacts
             WHERE session_id=?1 AND agent_id=?2 AND artifact_id=?3",
        )?;
        let mut results = read.query(params![session, agent, key])?;
        let row = results
            .next()?
            .ok_or_else(|| missing_media_error(block, key))?;
        let bytes = row
            .get_ref(0)?
            .as_blob()
            .map_err(|_| missing_media_error(block, key))?;
        verify_managed_blob(key, bytes).map_err(|err| {
            StoreError::References(Arc::new(MaterialError::ReferenceUnavailable {
                block_id: block,
                source: io::Error::new(io::ErrorKind::InvalidData, err.to_string()),
            }))
        })?;
        self.0.push((key.to_owned(), bytes.len()));
        Ok(bytes.len())
    }

    pub(crate) fn persist(
        self,
        conn: &Connection,
        session: &str,
        agent: &str,
    ) -> Result<(), StoreError> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut save = conn.prepare(
            "INSERT OR REPLACE INTO verified_media
            (session_id,agent_id,artifact_id,size,checksum) VALUES (?1,?2,?3,?4,?5)",
        )?;
        for (key, size) in self.0 {
            save.execute(params![
                session,
                agent,
                key,
                size as i64,
                stamp(session, agent, &key, size)
            ])?;
        }
        Ok(())
    }
}
