//! Rebuildable summaries for verified idle agents. `REPLACE` may bypass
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

/// Install the triggers that evict cached markers when history or artifacts change.
///
/// Call only after [`ensure`] has completed and the connection is in autocommit mode.
/// A healthy database needs only a catalog read. Missing triggers mean entries written
/// under the previous dependency set may be stale, so `v2:` tails are dropped while
/// older summaries are preserved.
pub(crate) fn ensure_dependencies(conn: &Connection) -> Result<(), StoreError> {
    const SOURCES: [&str; 2] = ["history_records", "artifacts"];

    let mut missing = false;
    for source in SOURCES {
        let present: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='trigger' AND tbl_name=?1
             AND name IN (?2,?3,?4)",
            params![
                source,
                format!("plain_agents_{source}_insert"),
                format!("plain_agents_{source}_update"),
                format!("plain_agents_{source}_delete")
            ],
            |row| row.get(0),
        )?;
        missing |= present != 3;
    }
    if !missing {
        return Ok(());
    }

    let tx = super::ImmediateTx::begin(conn)?;
    conn.execute("DELETE FROM plain_agents WHERE substr(tail,1,3)='v2:'", [])?;
    for source in SOURCES {
        conn.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS plain_agents_{source}_insert
                AFTER INSERT ON {source} BEGIN
                    DELETE FROM plain_agents
                        WHERE session_id=NEW.session_id AND agent_id=NEW.agent_id;
                END;
             CREATE TRIGGER IF NOT EXISTS plain_agents_{source}_update
                AFTER UPDATE ON {source} BEGIN
                    DELETE FROM plain_agents
                        WHERE session_id=OLD.session_id AND agent_id=OLD.agent_id;
                    DELETE FROM plain_agents
                        WHERE session_id=NEW.session_id AND agent_id=NEW.agent_id;
                END;
             CREATE TRIGGER IF NOT EXISTS plain_agents_{source}_delete
                AFTER DELETE ON {source} BEGIN
                    DELETE FROM plain_agents
                        WHERE session_id=OLD.session_id AND agent_id=OLD.agent_id;
                END;"
        ))?;
    }
    tx.commit()?;
    Ok(())
}
