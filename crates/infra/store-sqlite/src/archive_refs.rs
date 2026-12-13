//! Derived archive references. Only the exclusive reopen path uses this index.
use crate::error::StoreError;
use causa::kernel::BlockId;
use rusqlite::{Connection, Statement, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct References {
    pub(crate) media: BTreeMap<String, BlockId>,
    pub(crate) artifacts: HashSet<String>,
}

// Bump when validation or reference extraction changes. Bind all scope keys
// so copying a valid payload to a different record cannot authorize cleanup.
fn checksum(session: &str, agent: &str, record: &str, json: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"archive-refs-v1");
    for part in [session, agent, record, json] {
        hash.update(part.len().to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().into()
}

pub(crate) struct Index<'a> {
    query: Statement<'a>,
    session: &'a str,
    agent: &'a str,
}

impl<'a> Index<'a> {
    pub(crate) fn open(
        conn: &'a Connection,
        session: &'a str,
        agent: &'a str,
    ) -> Result<Self, StoreError> {
        crate::schema::archive_index::ensure_archive_index(conn)?;
        // Check existence through the covering key even if a legacy writer
        // deleted the parent with foreign keys disabled.
        let query = conn.prepare(
            "SELECT refs_json, checksum FROM archive_refs
             JOIN history_records USING(session_id, agent_id, record_id)
             WHERE session_id=?1 AND agent_id=?2 AND record_id=?3",
        )?;
        Ok(Self {
            query,
            session,
            agent,
        })
    }

    pub(crate) fn lookup(&mut self, record: &str) -> Result<Option<References>, StoreError> {
        let mut rows = self
            .query
            .query(params![self.session, self.agent, record])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let (Ok(json), Ok(saved)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_blob()) else {
            return Ok(None);
        };
        if saved != checksum(self.session, self.agent, record, json) {
            return Ok(None);
        }
        Ok(serde_json::from_str(json).ok())
    }
}

#[derive(Default)]
pub(crate) struct Pending(Vec<(String, String)>);

impl Pending {
    pub(crate) fn add(&mut self, record: &str, refs: &References) -> Result<(), StoreError> {
        self.0
            .push((record.to_owned(), serde_json::to_string(refs)?));
        Ok(())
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
        let mut insert = conn.prepare(
            "INSERT OR REPLACE INTO archive_refs
             (session_id,agent_id,record_id,refs_json,checksum) VALUES(?1,?2,?3,?4,?5)",
        )?;
        for (record, json) in self.0 {
            insert.execute(params![
                session,
                agent,
                record,
                json,
                checksum(session, agent, &record, &json)
            ])?;
        }
        Ok(())
    }
}
