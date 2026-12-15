//! SQLite row serialization and decoding codecs for [`StoredSessionSnapshot`].

mod summary;

use crate::error::StoreError;
use crate::record::{RecordFingerprint, StoredSessionSnapshot, WireSessionUsage};
use crate::schema::read_user_version;
use causa::kernel::Context;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tars_context::material::decode_stored;
use tars_kernel::definition::{SessionDefinition, SessionModelOverride};
use tars_kernel::history::HistoryRecordEntry;
use tars_kernel::policy::PermissionMode;
use tars_kernel::time::created_at_from_id;

pub(crate) use summary::{
    RawSessionSummaryRow, decode_session_summary_row, session_summary_select_sql,
};

/// Maximum serialized record byte size accepted by the SQLite session store.
pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;
pub(super) const CANONICAL_POLICY_FORMAT: &str = "tars-session-v2.4";
const CANONICAL_POLICY_JSON: &str = r#"{"format":"tars-session-v2.4"}"#;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredSessionPolicy {
    pub(crate) format: String,
}

pub(crate) struct RawSessionRow {
    pub(crate) session_id: String,
    pub(crate) revision: i64,
    pub(crate) last_commit_id: String,
    pub(crate) policy_json: String,
    pub(crate) entry_agent_id: String,
    pub(crate) title: Option<String>,
    pub(crate) permission_mode: Option<String>,
    pub(crate) auto_compact: Option<i64>,
    pub(crate) compact_threshold: Option<i64>,
    pub(crate) session_usage_json: Option<String>,
    pub(crate) updated_at_ms: i64,
    pub(crate) agent_id: Option<String>,
    pub(crate) definition_json: Option<String>,
    pub(crate) context_json: Option<String>,
    pub(crate) history_index_json: Option<String>,
    pub(crate) agent_usage_json: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) model_override_json: Option<String>,
}

impl RawSessionRow {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session_id: row.get(0)?,
            revision: row.get(1)?,
            last_commit_id: row.get(2)?,
            policy_json: row.get(3)?,
            entry_agent_id: row.get(4)?,
            title: row.get(5)?,
            permission_mode: row.get(6)?,
            auto_compact: row.get(7)?,
            compact_threshold: row.get(8)?,
            session_usage_json: row.get(9)?,
            updated_at_ms: row.get(10)?,
            agent_id: row.get(11)?,
            definition_json: row.get(12)?,
            context_json: row.get(13)?,
            history_index_json: row.get(14)?,
            agent_usage_json: row.get(15)?,
            reasoning_effort: row.get(16)?,
            model_override_json: row.get(17)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SerializedRecordColumns {
    pub(crate) policy_json: String,
    pub(crate) definition_json: String,
    pub(crate) context_json: String,
    pub(crate) history_index_json: String,
    pub(crate) model_override_json: Option<String>,
    pub(crate) usage_json: Option<String>,
    pub(crate) total_bytes: usize,
}

/// Outcome of single-pass column measurement: holds the pre-serialized SQLite
/// columns when total size fits [`MAX_RECORD_BYTES`], or `None` once exceeded
/// while still producing the exact byte count and SHA-256 digest.
#[derive(Debug)]
pub(crate) struct MeasuredSnapshotColumns {
    pub(crate) columns: Option<SerializedRecordColumns>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) total_bytes: usize,
    pub(crate) digest: [u8; 32],
}

/// Serialize `record` into normalized SQLite columns and compute its SHA-256
/// digest in a single serialization pass.
pub(crate) fn measure_snapshot_columns(
    record: &StoredSessionSnapshot,
) -> Result<MeasuredSnapshotColumns, StoreError> {
    let policy_json = CANONICAL_POLICY_JSON.to_owned();
    let definition_json = serde_json::to_string(&record.definition)?;
    let context_json = serde_json::to_string(&record.context)?;
    let history_index_json = serde_json::to_string(&record.history)?;
    let model_override_json = record
        .model_override
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let usage_json = record
        .usage
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let total_bytes = policy_json.len()
        + definition_json.len()
        + context_json.len()
        + history_index_json.len()
        + model_override_json.as_deref().map_or(0, str::len)
        + usage_json.as_deref().map_or(0, str::len);
    let columns = SerializedRecordColumns {
        policy_json,
        definition_json,
        context_json,
        history_index_json,
        model_override_json,
        usage_json,
        total_bytes,
    };
    let digest = hash_snapshot_columns(record, &columns);
    Ok(MeasuredSnapshotColumns {
        columns: (total_bytes <= MAX_RECORD_BYTES).then_some(columns),
        total_bytes,
        digest,
    })
}

/// Serialize `record` into its stored columns with [`MAX_RECORD_BYTES`] enforcement
/// without computing a SHA-256 commit digest (used by `fork_session` and `import_legacy_v2_4`).
pub(crate) fn serialize_record_columns(
    record: &StoredSessionSnapshot,
) -> Result<SerializedRecordColumns, StoreError> {
    let mut total_bytes = CANONICAL_POLICY_JSON.len();
    let check = |total: &mut usize, added: usize| -> Result<(), StoreError> {
        *total = total
            .checked_add(added)
            .filter(|&sum| sum <= MAX_RECORD_BYTES)
            .ok_or(StoreError::RecordTooLarge {
                limit: MAX_RECORD_BYTES,
            })?;
        Ok(())
    };
    let definition_json = serde_json::to_string(&record.definition)?;
    check(&mut total_bytes, definition_json.len())?;
    let context_json = serde_json::to_string(&record.context)?;
    check(&mut total_bytes, context_json.len())?;
    let history_index_json = serde_json::to_string(&record.history)?;
    check(&mut total_bytes, history_index_json.len())?;
    let model_override_json = match &record.model_override {
        Some(ov) => {
            let s = serde_json::to_string(ov)?;
            check(&mut total_bytes, s.len())?;
            Some(s)
        }
        None => None,
    };
    let usage_json = match &record.usage {
        Some(u) => {
            let s = serde_json::to_string(u)?;
            check(&mut total_bytes, s.len())?;
            Some(s)
        }
        None => None,
    };
    Ok(SerializedRecordColumns {
        policy_json: CANONICAL_POLICY_JSON.to_owned(),
        definition_json,
        context_json,
        history_index_json,
        model_override_json,
        usage_json,
        total_bytes,
    })
}

/// Borrow the already-serialized normalized columns after verifying `MAX_RECORD_BYTES`,
/// performing zero additional `serde_json` passes.
pub(crate) fn serialize_measured_record_columns(
    columns: Option<&SerializedRecordColumns>,
) -> Result<&SerializedRecordColumns, StoreError> {
    columns.ok_or(StoreError::RecordTooLarge {
        limit: MAX_RECORD_BYTES,
    })
}

#[allow(clippy::too_many_arguments)]
fn hash_normalized_parts(
    conversation_id: &str,
    revision: u64,
    last_commit_id: &str,
    title: Option<&str>,
    updated_at_ms: u64,
    permission_mode: Option<&str>,
    auto_compact: Option<bool>,
    compact_threshold: Option<u8>,
    reasoning_effort: Option<&str>,
    policy_json: &str,
    definition_json: &str,
    context_json: &str,
    history_index_json: &str,
    model_override_json: Option<&str>,
    usage_json: Option<&str>,
) -> [u8; 32] {
    fn put(hasher: &mut Sha256, tag: u8, bytes: &[u8]) {
        hasher.update([tag]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    fn put_opt(hasher: &mut Sha256, tag: u8, value: Option<&str>) {
        match value {
            Some(s) => put(hasher, tag, s.as_bytes()),
            None => hasher.update([0]),
        }
    }
    fn put_col(hasher: &mut Sha256, tag: u8, col: &str) {
        hasher.update([tag]);
        hasher.update(col.as_bytes());
        hasher.update([0xff]);
        hasher.update((col.len() as u64).to_le_bytes());
    }
    fn put_col_opt(hasher: &mut Sha256, tag: u8, col: Option<&str>) {
        match col {
            Some(s) => put_col(hasher, tag, s),
            None => hasher.update([0]),
        }
    }
    let mut hasher = Sha256::new();
    put(&mut hasher, 1, conversation_id.as_bytes());
    put(&mut hasher, 2, &revision.to_le_bytes());
    put(&mut hasher, 3, last_commit_id.as_bytes());
    put_opt(&mut hasher, 4, title);
    put(&mut hasher, 5, &updated_at_ms.to_le_bytes());
    put_opt(&mut hasher, 6, permission_mode);
    match auto_compact {
        Some(false) => hasher.update([7, 0]),
        Some(true) => hasher.update([7, 1]),
        None => hasher.update([0]),
    }
    match compact_threshold {
        Some(v) => hasher.update([8, v]),
        None => hasher.update([0]),
    }
    put_opt(&mut hasher, 9, reasoning_effort);
    put_col(&mut hasher, 10, policy_json);
    put_col(&mut hasher, 11, definition_json);
    put_col(&mut hasher, 12, context_json);
    put_col(&mut hasher, 13, history_index_json);
    put_col_opt(&mut hasher, 14, model_override_json);
    put_col_opt(&mut hasher, 15, usage_json);
    hasher.finalize().into()
}

/// Compute a deterministic SHA-256 digest over `record`'s scalar header and
/// pre-serialized column strings.
pub(crate) fn hash_snapshot_columns(
    record: &StoredSessionSnapshot,
    columns: &SerializedRecordColumns,
) -> [u8; 32] {
    hash_normalized_parts(
        &record.conversation_id,
        record.revision,
        &record.last_commit_id,
        record.title.as_deref(),
        record.updated_at_ms,
        record.permission_mode.map(|m| m.as_str()),
        record.auto_compact,
        record.compact_threshold,
        record.reasoning_effort.as_deref(),
        &columns.policy_json,
        &columns.definition_json,
        &columns.context_json,
        &columns.history_index_json,
        columns.model_override_json.as_deref(),
        columns.usage_json.as_deref(),
    )
}

pub(crate) fn upsert_session_and_entry_agent(
    conn: &Connection,
    record: &StoredSessionSnapshot,
    columns: &SerializedRecordColumns,
) -> Result<(), StoreError> {
    let created_at_ms = created_at_from_id(&record.conversation_id).unwrap_or(record.updated_at_ms);
    let created_at_ms_i64 = i64::try_from(created_at_ms)
        .map_err(|_| StoreError::InvalidDatabase("created_at_ms overflows i64".into()))?;
    let updated_at_ms_i64 = i64::try_from(record.updated_at_ms)
        .map_err(|_| StoreError::InvalidDatabase("updated_at_ms overflows i64".into()))?;
    let revision_i64 = i64::try_from(record.revision)
        .map_err(|_| StoreError::InvalidDatabase("revision overflows i64".into()))?;
    let permission_mode = record.permission_mode.map(|mode| mode.as_str());
    let auto_compact = record.auto_compact.map(i64::from);
    let compact_threshold = record.compact_threshold.map(i64::from);

    conn.execute(
        "INSERT INTO sessions (
            session_id, revision, last_commit_id, policy_json, entry_agent_id,
            title, permission_mode, auto_compact, compact_threshold, reasoning_effort,
            model_override_json, usage_json, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(session_id) DO UPDATE SET
            revision = excluded.revision,
            last_commit_id = excluded.last_commit_id,
            policy_json = excluded.policy_json,
            entry_agent_id = excluded.entry_agent_id,
            title = excluded.title,
            permission_mode = excluded.permission_mode,
            auto_compact = excluded.auto_compact,
            compact_threshold = excluded.compact_threshold,
            reasoning_effort = excluded.reasoning_effort,
            model_override_json = excluded.model_override_json,
            usage_json = excluded.usage_json,
            updated_at_ms = excluded.updated_at_ms",
        params![
            record.conversation_id,
            revision_i64,
            record.last_commit_id,
            columns.policy_json,
            record.conversation_id,
            record.title,
            permission_mode,
            auto_compact,
            compact_threshold,
            record.reasoning_effort,
            columns.model_override_json,
            columns.usage_json,
            created_at_ms_i64,
            updated_at_ms_i64,
        ],
    )?;

    conn.execute(
        "INSERT INTO agents (
            session_id, agent_id, name, preset_name, interaction,
            definition_json, material_revision, context_json, history_index_json,
            usage_json, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, 'main', NULL, 'reusable', ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(session_id, agent_id) DO UPDATE SET
            definition_json = excluded.definition_json,
            material_revision = excluded.material_revision,
            context_json = excluded.context_json,
            history_index_json = excluded.history_index_json,
            usage_json = excluded.usage_json,
            updated_at_ms = excluded.updated_at_ms",
        params![
            record.conversation_id,
            record.conversation_id,
            columns.definition_json,
            revision_i64,
            columns.context_json,
            columns.history_index_json,
            columns.usage_json,
            created_at_ms_i64,
            updated_at_ms_i64,
        ],
    )?;
    Ok(())
}

pub(crate) fn read_session_record(
    conn: &Connection,
    id: &str,
) -> Result<Option<StoredSessionSnapshot>, StoreError> {
    read_session_record_with_entry_agent(conn, id).map(|opt| opt.map(|(record, _)| record))
}

fn query_raw_session_row(conn: &Connection, id: &str) -> Result<Option<RawSessionRow>, StoreError> {
    let version = read_user_version(conn)?;
    let sql = session_select_sql(version, Some("s.session_id = ?1"), None);
    Ok(conn
        .query_row(&sql, params![id], RawSessionRow::from_row)
        .optional()?)
}

/// Fast pre-write baseline check: when the persisted SQLite row hashes to the exact
/// `expected_baseline` already validated by this [`Writer`] (and is not an idempotent
/// replay matching `replay_commit_id`), skip deserializing `context_json` into a full
/// `Context` AST. Any mismatch or first-read falls back to full [`decode_session_row`].
pub(crate) fn read_session_fingerprint_fast(
    conn: &Connection,
    id: &str,
    expected_baseline: Option<&RecordFingerprint>,
    replay_commit_id: &str,
) -> Result<Option<(Option<StoredSessionSnapshot>, RecordFingerprint)>, StoreError> {
    let Some(row) = query_raw_session_row(conn, id)? else {
        return Ok(None);
    };
    if let Some(base) = expected_baseline
        && row.last_commit_id != replay_commit_id
        && row.session_id == id
        && row.entry_agent_id == id
        && row.agent_id.as_deref() == Some(id)
        && let Ok(policy) = serde_json::from_str::<StoredSessionPolicy>(&row.policy_json)
        && policy.format == CANONICAL_POLICY_FORMAT
        && let (Some(def_json), Some(ctx_json)) = (&row.definition_json, &row.context_json)
    {
        let hist_json = row.history_index_json.as_deref().unwrap_or("[]");
        let usage_json = row
            .session_usage_json
            .as_deref()
            .or(row.agent_usage_json.as_deref());
        let total_bytes = row.policy_json.len()
            + def_json.len()
            + ctx_json.len()
            + hist_json.len()
            + row.model_override_json.as_deref().map_or(0, str::len)
            + usage_json.map_or(0, str::len);
        if total_bytes <= MAX_RECORD_BYTES
            && let Ok(scalars) = validate_scalar_columns(
                row.revision,
                row.updated_at_ms,
                row.permission_mode.as_deref(),
                row.auto_compact,
                row.compact_threshold,
            )
        {
            let digest = hash_normalized_parts(
                &row.session_id,
                scalars.revision,
                &row.last_commit_id,
                row.title.as_deref(),
                scalars.updated_at_ms,
                scalars.permission_mode.map(|m| m.as_str()),
                scalars.auto_compact,
                scalars.compact_threshold,
                row.reasoning_effort.as_deref(),
                &row.policy_json,
                def_json,
                ctx_json,
                hist_json,
                row.model_override_json.as_deref(),
                usage_json,
            );
            let fp = RecordFingerprint {
                revision: scalars.revision,
                last_commit_id: row.last_commit_id.clone(),
                digest,
            };
            if &fp == base {
                return Ok(Some((None, fp)));
            }
        }
    }
    let decoded = decode_session_row(row, id)?;
    let measured = measure_snapshot_columns(&decoded)?;
    let fp = RecordFingerprint {
        revision: decoded.revision,
        last_commit_id: decoded.last_commit_id.clone(),
        digest: measured.digest,
    };
    Ok(Some((Some(decoded), fp)))
}

/// Post-commit read-back verification comparing every persisted column byte-for-byte
/// against `expected` and `columns` without re-parsing `context_json` into an AST.
pub(crate) fn verify_committed_snapshot(
    conn: &Connection,
    id: &str,
    expected: &StoredSessionSnapshot,
    columns: &SerializedRecordColumns,
) -> Result<(), StoreError> {
    let Some(row) = query_raw_session_row(conn, id)? else {
        return Err(StoreError::ConfirmationUnknown);
    };
    let expected_rev_i64 =
        i64::try_from(expected.revision).map_err(|_| StoreError::ConfirmationUnknown)?;
    let expected_updated_i64 =
        i64::try_from(expected.updated_at_ms).map_err(|_| StoreError::ConfirmationUnknown)?;
    let matches = row.session_id == expected.conversation_id
        && row.entry_agent_id == expected.conversation_id
        && row.agent_id.as_deref() == Some(expected.conversation_id.as_str())
        && row.revision == expected_rev_i64
        && row.last_commit_id == expected.last_commit_id
        && row.policy_json == columns.policy_json
        && row.title == expected.title
        && row.updated_at_ms == expected_updated_i64
        && row.permission_mode.as_deref() == expected.permission_mode.map(|m| m.as_str())
        && row.auto_compact == expected.auto_compact.map(i64::from)
        && row.compact_threshold == expected.compact_threshold.map(i64::from)
        && row.reasoning_effort == expected.reasoning_effort
        && row.model_override_json == columns.model_override_json
        && row.session_usage_json == columns.usage_json
        && row.definition_json.as_deref() == Some(columns.definition_json.as_str())
        && row.context_json.as_deref() == Some(columns.context_json.as_str())
        && row.history_index_json.as_deref() == Some(columns.history_index_json.as_str())
        && row.agent_usage_json == columns.usage_json;
    if !matches {
        return Err(StoreError::ConfirmationUnknown);
    }
    Ok(())
}

pub(crate) fn session_select_sql(
    version: u32,
    where_clause: Option<&str>,
    order_clause: Option<&str>,
) -> String {
    let reasoning_col = if version >= 3 {
        "s.reasoning_effort"
    } else {
        "NULL AS reasoning_effort"
    };
    let model_override_col = if version >= 7 {
        "s.model_override_json"
    } else {
        "NULL AS model_override_json"
    };
    let where_part = where_clause
        .map(|clause| format!(" WHERE {clause}"))
        .unwrap_or_default();
    let order_part = order_clause
        .map(|clause| format!(" ORDER BY {clause}"))
        .unwrap_or_default();
    format!(
        "SELECT
            s.session_id,
            s.revision,
            s.last_commit_id,
            s.policy_json,
            s.entry_agent_id,
            s.title,
            s.permission_mode,
            s.auto_compact,
            s.compact_threshold,
            s.usage_json,
            s.updated_at_ms,
            a.agent_id,
            a.definition_json,
            a.context_json,
            a.history_index_json,
            a.usage_json,
            {reasoning_col},
            {model_override_col}
         FROM sessions s
         LEFT JOIN agents a
           ON s.session_id = a.session_id
          AND s.entry_agent_id = a.agent_id{where_part}{order_part}"
    )
}

pub(crate) fn read_session_record_with_entry_agent(
    conn: &Connection,
    id: &str,
) -> Result<Option<(StoredSessionSnapshot, String)>, StoreError> {
    let raw = query_raw_session_row(conn, id)?;
    raw.map(|row| {
        let entry_agent_id = row.entry_agent_id.clone();
        decode_session_row(row, id).map(|record| (record, entry_agent_id))
    })
    .transpose()
}

pub(super) struct ValidatedScalarColumns {
    pub(super) revision: u64,
    pub(super) updated_at_ms: u64,
    pub(super) permission_mode: Option<PermissionMode>,
    pub(super) auto_compact: Option<bool>,
    pub(super) compact_threshold: Option<u8>,
}

pub(super) fn validate_scalar_columns(
    raw_revision: i64,
    raw_updated_at_ms: i64,
    raw_permission_mode: Option<&str>,
    raw_auto_compact: Option<i64>,
    raw_compact_threshold: Option<i64>,
) -> Result<ValidatedScalarColumns, StoreError> {
    let revision = u64::try_from(raw_revision).map_err(|_| StoreError::InvalidRevision)?;
    if revision == 0 {
        return Err(StoreError::InvalidRevision);
    }
    let updated_at_ms = u64::try_from(raw_updated_at_ms)
        .map_err(|_| StoreError::InvalidDatabase("negative updated_at_ms".into()))?;
    let permission_mode = raw_permission_mode
        .map(|raw| {
            raw.parse::<PermissionMode>().map_err(|error| {
                StoreError::InvalidDatabase(format!("invalid permission_mode: {error}"))
            })
        })
        .transpose()?;
    let auto_compact = match raw_auto_compact {
        None => None,
        Some(0) => Some(false),
        Some(1) => Some(true),
        Some(other) => {
            return Err(StoreError::InvalidDatabase(format!(
                "invalid auto_compact flag: {other}"
            )));
        }
    };
    let compact_threshold = raw_compact_threshold
        .map(|value| {
            u8::try_from(value).map_err(|_| {
                StoreError::InvalidDatabase(format!("invalid compact_threshold: {value}"))
            })
        })
        .transpose()?;
    Ok(ValidatedScalarColumns {
        revision,
        updated_at_ms,
        permission_mode,
        auto_compact,
        compact_threshold,
    })
}

pub(crate) fn decode_session_row(
    row: RawSessionRow,
    expected_id: &str,
) -> Result<StoredSessionSnapshot, StoreError> {
    let policy: StoredSessionPolicy = serde_json::from_str(&row.policy_json)?;
    if policy.format != CANONICAL_POLICY_FORMAT {
        return Err(StoreError::UnsupportedFormat(policy.format));
    }

    let definition_json = row.definition_json.ok_or_else(|| {
        StoreError::InvalidDatabase(format!(
            "missing entry agent row for session {}",
            row.session_id
        ))
    })?;
    let context_json = row.context_json.ok_or_else(|| {
        StoreError::InvalidDatabase(format!(
            "missing context for entry agent of session {}",
            row.session_id
        ))
    })?;
    let history_index_json = row.history_index_json.unwrap_or_else(|| "[]".to_owned());
    let _ = row.agent_id;
    let _ = row.entry_agent_id;

    let usage_json = row.session_usage_json.or(row.agent_usage_json);
    let total_bytes = row.policy_json.len()
        + definition_json.len()
        + context_json.len()
        + history_index_json.len()
        + row.model_override_json.as_deref().map_or(0, str::len)
        + usage_json.as_deref().map_or(0, str::len);
    if total_bytes > MAX_RECORD_BYTES {
        return Err(StoreError::RecordTooLarge {
            limit: MAX_RECORD_BYTES,
        });
    }

    let ValidatedScalarColumns {
        revision,
        updated_at_ms,
        permission_mode,
        auto_compact,
        compact_threshold,
    } = validate_scalar_columns(
        row.revision,
        row.updated_at_ms,
        row.permission_mode.as_deref(),
        row.auto_compact,
        row.compact_threshold,
    )?;

    let definition: SessionDefinition = serde_json::from_str(&definition_json)?;
    let context: Context = decode_stored(context_json.as_bytes())?;
    let history: Vec<HistoryRecordEntry> = serde_json::from_str(&history_index_json)?;
    let model_override: Option<SessionModelOverride> = row
        .model_override_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let usage: Option<WireSessionUsage> = usage_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;

    let record = StoredSessionSnapshot {
        conversation_id: row.session_id,
        revision,
        last_commit_id: row.last_commit_id,
        definition,
        context,
        title: row.title,
        updated_at_ms,
        permission_mode,
        auto_compact,
        compact_threshold,
        reasoning_effort: row.reasoning_effort,
        model_override,
        history,
        usage,
    };
    record.validate(expected_id)?;
    Ok(record)
}
