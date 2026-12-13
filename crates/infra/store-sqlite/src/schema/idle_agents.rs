//! Rebuildable checksum cache for agents with no media or history. `REPLACE` may bypass
//! the delete trigger when recursive triggers are off, so evict on INSERT too.
use crate::error::StoreError;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

pub(crate) fn stamp(session: &str, agent: &str, revision: u64, tail: &str) -> [u8; 32] {
    Sha256::digest(format!(
        "plain-agent-v1/{session}/{agent}/{revision}/{tail}"
    ))
    .into()
}

pub(crate) fn remember(
    conn: &Connection,
    session: &str,
    agent: &str,
    revision: u64,
    tail: &str,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT OR REPLACE INTO plain_agents(session_id,agent_id,material_revision,tail,checksum)
        VALUES(?1,?2,?3,?4,?5)",
        params![
            session,
            agent,
            i64::try_from(revision)
                .map_err(|_| StoreError::InvalidDatabase("invalid agent revision".into()))?,
            tail,
            stamp(session, agent, revision, tail)
        ],
    )?;
    Ok(())
}

/// Install the cache and its eviction triggers, rebuilding when incomplete.
///
/// Reuse the outbox transaction when present. On reopen a
/// healthy database needs only a read. Missing triggers invalidate all entries.
pub(crate) fn ensure(conn: &Connection) -> Result<(), StoreError> {
    let objects: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE (type='table' AND name='plain_agents')
         OR (type='trigger' AND tbl_name='agents'
             AND name IN ('plain_agents_insert','plain_agents_update','plain_agents_delete'))",
        [],
        |row| row.get(0),
    )?;
    if objects == 4 {
        return Ok(());
    }
    let tx = conn
        .is_autocommit()
        .then(|| super::ImmediateTx::begin(conn))
        .transpose()?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS plain_agents (
            session_id TEXT NOT NULL, agent_id TEXT NOT NULL,
            material_revision INTEGER NOT NULL, tail TEXT NOT NULL, checksum BLOB NOT NULL,
            PRIMARY KEY (session_id, agent_id),
            FOREIGN KEY (session_id, agent_id)
                REFERENCES agents(session_id, agent_id) ON DELETE CASCADE
        ) WITHOUT ROWID;
        DELETE FROM plain_agents;
        CREATE TRIGGER IF NOT EXISTS plain_agents_insert AFTER INSERT ON agents BEGIN
            DELETE FROM plain_agents WHERE session_id=NEW.session_id
                AND agent_id=NEW.agent_id;
        END;
        CREATE TRIGGER IF NOT EXISTS plain_agents_update AFTER UPDATE ON agents BEGIN
            DELETE FROM plain_agents WHERE session_id=OLD.session_id
                AND agent_id=OLD.agent_id;
            DELETE FROM plain_agents WHERE session_id=NEW.session_id
                AND agent_id=NEW.agent_id;
        END;
        CREATE TRIGGER IF NOT EXISTS plain_agents_delete AFTER DELETE ON agents BEGIN
            DELETE FROM plain_agents WHERE session_id=OLD.session_id
                AND agent_id=OLD.agent_id;
        END;",
    )?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(())
}
