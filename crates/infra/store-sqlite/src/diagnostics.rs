//! Read-only SQLite database diagnostics for `tars doctor`.

use crate::error::StoreError;
use crate::schema::{SCHEMA_VERSION, open_read_only, read_user_version};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Result of inspecting the SQLite store file read-only without mutating WAL/SHM state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqliteProbeOutcome {
    /// Database opened cleanly and responded to a session count query.
    Readable {
        /// `PRAGMA user_version` recorded in the database.
        schema_version: u32,
        /// Total row count in the `sessions` table.
        session_count: i64,
    },
    /// Database schema version was readable, but querying `sessions` failed.
    SessionsTableError(String),
}

fn db_sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn percent_encode_sqlite_uri_path(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            '\\' if cfg!(windows) => encoded.push('/'),
            _ => encoded.push(ch),
        }
    }
    encoded
}

fn sqlite_immutable_uri(db_path: &Path) -> Option<String> {
    let abs = std::path::absolute(db_path).ok()?;
    let raw = abs.to_str()?;
    #[cfg(windows)]
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let encoded = percent_encode_sqlite_uri_path(raw);
    let prefix = if encoded.starts_with('/') {
        "file://"
    } else {
        "file:///"
    };
    Some(format!("{prefix}{encoded}?immutable=1"))
}

fn open_sqlite_for_doctor(db_path: &Path) -> Result<Option<(Connection, u32)>, StoreError> {
    let wal_path = db_sidecar_path(db_path, "-wal");
    let shm_path = db_sidecar_path(db_path, "-shm");
    let wal_absent_or_empty = match fs::metadata(&wal_path) {
        Ok(meta) => meta.is_file() && meta.len() == 0,
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    let shm_absent = matches!(
        fs::metadata(&shm_path),
        Err(err) if err.kind() == io::ErrorKind::NotFound
    );

    if wal_absent_or_empty
        && shm_absent
        && let Some(uri) = sqlite_immutable_uri(db_path)
    {
        let conn = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        let version = read_user_version(&conn)?;
        if version > SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchemaVersion {
                found: version,
                supported: SCHEMA_VERSION,
            });
        }
        if version == 0 {
            return Err(StoreError::InvalidDatabase(
                "SQLite store schema is uninitialized (user_version = 0)".into(),
            ));
        }
        return Ok(Some((conn, version)));
    }

    let Some(conn) = open_read_only(db_path)? else {
        return Ok(None);
    };
    let version = read_user_version(&conn)?;
    Ok(Some((conn, version)))
}

/// Probe `<store_dir>/tars.db` read-only and verify the `sessions` table count.
///
/// Returns `Ok(None)` when the database does not exist.
pub fn probe_sqlite_store(db_path: &Path) -> Result<Option<SqliteProbeOutcome>, StoreError> {
    let Some((conn, schema_version)) = open_sqlite_for_doctor(db_path)? else {
        return Ok(None);
    };
    match conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(session_count) => Ok(Some(SqliteProbeOutcome::Readable {
            schema_version,
            session_count,
        })),
        Err(err) => Ok(Some(SqliteProbeOutcome::SessionsTableError(
            err.to_string(),
        ))),
    }
}
