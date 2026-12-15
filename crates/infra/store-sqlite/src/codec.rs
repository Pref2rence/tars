//! SQLite row serialization and decoding codecs for [`SavedSessionRecord`].

use crate::connection::RecordMeasurement;
use crate::error::StoreError;
use crate::record::{RECORD_FORMAT, SavedSessionRecord, WireSessionUsage};
use crate::schema::read_user_version;
use causa::kernel::Context;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use tars_context::material::decode_stored;
use tars_kernel::definition::{
    DefinitionError, MAX_COMPACT_THRESHOLD, MIN_COMPACT_THRESHOLD, SavedSessionSummary,
    SessionDefinition, SessionModelOverride, validate_reasoning_effort,
};
use tars_kernel::history::HistoryRecordEntry;
use tars_kernel::policy::PermissionMode;
use tars_kernel::time::created_at_from_id;

/// Maximum serialized record byte size accepted by the SQLite session store.
pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredSessionPolicy {
    pub(crate) format: String,
}

pub(crate) struct RawSessionSummaryRow {
    pub(crate) session_id: String,
    pub(crate) revision: i64,
    pub(crate) policy_json: String,
    pub(crate) title: Option<String>,
    pub(crate) permission_mode: Option<String>,
    pub(crate) auto_compact: Option<i64>,
    pub(crate) compact_threshold: Option<i64>,
    pub(crate) updated_at_ms: i64,
    pub(crate) definition_json: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) model_override_json: Option<String>,
    pub(crate) usage_json: Option<String>,
    pub(crate) context_block_count: Option<i64>,
    pub(crate) history_valid: i64,
    pub(crate) total_bytes: i64,
}

impl RawSessionSummaryRow {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session_id: row.get(0)?,
            revision: row.get(1)?,
            policy_json: row.get(2)?,
            title: row.get(3)?,
            permission_mode: row.get(4)?,
            auto_compact: row.get(5)?,
            compact_threshold: row.get(6)?,
            updated_at_ms: row.get(7)?,
            definition_json: row.get(8)?,
            reasoning_effort: row.get(9)?,
            model_override_json: row.get(10)?,
            usage_json: row.get(11)?,
            context_block_count: row.get(12)?,
            history_valid: row.get(13)?,
            total_bytes: row.get(14)?,
        })
    }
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

pub(crate) struct SerializedRecordColumns {
    pub(crate) policy_json: String,
    pub(crate) definition_json: String,
    pub(crate) context_json: String,
    pub(crate) history_index_json: String,
    pub(crate) model_override_json: Option<String>,
    pub(crate) usage_json: Option<String>,
    pub(crate) total_bytes: usize,
}

/// Serialize `record` into its stored columns, including an independent full-wire
/// size pre-check for callers that have not already hashed the whole record
/// (legacy import and fork).
pub(crate) fn serialize_record_columns(
    record: &SavedSessionRecord,
) -> Result<SerializedRecordColumns, StoreError> {
    let wire_bytes = measure_wire_bytes(record)?;
    serialize_columns(record, wire_bytes)
}

/// Serialize the already-hashed record of `measurement`, reusing the exact JSON byte
/// count that pass observed instead of serializing the whole record again.
pub(crate) fn serialize_measured_record_columns(
    measurement: &RecordMeasurement<'_>,
) -> Result<SerializedRecordColumns, StoreError> {
    let wire_bytes = measurement.json_bytes();
    if wire_bytes > MAX_RECORD_BYTES {
        return Err(StoreError::RecordTooLarge {
            limit: MAX_RECORD_BYTES,
        });
    }
    serialize_columns(measurement.record(), wire_bytes)
}

/// Check the full wire payload footprint first to match MAX_RECORD_BYTES strictly.
fn measure_wire_bytes(record: &SavedSessionRecord) -> Result<usize, StoreError> {
    struct BoundedCounter {
        remaining: usize,
        written: usize,
        exceeded: bool,
    }
    impl Write for BoundedCounter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.len() > self.remaining {
                self.exceeded = true;
                return Err(io::Error::other("session record size limit"));
            }
            self.remaining -= buf.len();
            self.written += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut counter = BoundedCounter {
        remaining: MAX_RECORD_BYTES,
        written: 0,
        exceeded: false,
    };
    let wire_res = serde_json::to_writer(&mut counter, record);
    if counter.exceeded {
        return Err(StoreError::RecordTooLarge {
            limit: MAX_RECORD_BYTES,
        });
    }
    wire_res?;
    Ok(counter.written)
}

/// Split an already size-checked record into its stored columns.
///
/// `wire_bytes` is the measured full-wire size of exactly this record; it only guides
/// the Context buffer pre-allocation and never replaces the per-column total limit.
fn serialize_columns(
    record: &SavedSessionRecord,
    wire_bytes: usize,
) -> Result<SerializedRecordColumns, StoreError> {
    fn serialize_bounded<T: Serialize>(
        value: &T,
        remaining: &mut usize,
        initial_cap: usize,
    ) -> Result<String, StoreError> {
        struct BoundedBuf {
            bytes: Vec<u8>,
            remaining: usize,
            exceeded: bool,
        }
        impl Write for BoundedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if buf.len() > self.remaining {
                    self.exceeded = true;
                    return Err(io::Error::other("session record size limit"));
                }
                self.remaining -= buf.len();
                self.bytes.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut buf = BoundedBuf {
            bytes: Vec::with_capacity(initial_cap),
            remaining: *remaining,
            exceeded: false,
        };
        let res = serde_json::to_writer(&mut buf, value);
        if buf.exceeded {
            return Err(StoreError::RecordTooLarge {
                limit: MAX_RECORD_BYTES,
            });
        }
        res?;
        *remaining = buf.remaining;
        String::from_utf8(buf.bytes)
            .map_err(|e| StoreError::InvalidDatabase(format!("non-UTF-8 JSON serialization: {e}")))
    }

    let mut remaining = MAX_RECORD_BYTES;
    let context_cap = wire_bytes.min(remaining);
    let policy_json = serialize_bounded(
        &StoredSessionPolicy {
            format: record.format.clone(),
        },
        &mut remaining,
        0,
    )?;
    let definition_json = serialize_bounded(&record.definition, &mut remaining, 0)?;
    let context_json = serialize_bounded(&record.context, &mut remaining, context_cap)?;
    let history_index_json = serialize_bounded(&record.history, &mut remaining, 0)?;
    let model_override_json = match &record.model_override {
        Some(model_override) => Some(serialize_bounded(model_override, &mut remaining, 0)?),
        None => None,
    };
    let usage_json = match &record.usage {
        Some(usage) => Some(serialize_bounded(usage, &mut remaining, 0)?),
        None => None,
    };
    let total_bytes = MAX_RECORD_BYTES - remaining;
    Ok(SerializedRecordColumns {
        policy_json,
        definition_json,
        context_json,
        history_index_json,
        model_override_json,
        usage_json,
        total_bytes,
    })
}

pub(crate) fn upsert_session_and_entry_agent(
    conn: &Connection,
    record: &SavedSessionRecord,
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
) -> Result<Option<SavedSessionRecord>, StoreError> {
    read_session_record_with_entry_agent(conn, id).map(|opt| opt.map(|(record, _)| record))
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
) -> Result<Option<(SavedSessionRecord, String)>, StoreError> {
    let version = read_user_version(conn)?;
    let sql = session_select_sql(version, Some("s.session_id = ?1"), None);
    let raw = conn
        .query_row(&sql, params![id], RawSessionRow::from_row)
        .optional()?;
    raw.map(|row| {
        let entry_agent_id = row.entry_agent_id.clone();
        decode_session_row(row, id).map(|record| (record, entry_agent_id))
    })
    .transpose()
}

pub(crate) fn session_summary_select_sql(
    version: u32,
    where_clause: Option<&str>,
    order_clause: Option<&str>,
) -> String {
    let reasoning_col = if version >= 3 {
        "s.reasoning_effort"
    } else {
        "NULL"
    };
    let model_override_col = if version >= 7 {
        "s.model_override_json"
    } else {
        "NULL"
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
            s.policy_json,
            s.title,
            s.permission_mode,
            s.auto_compact,
            s.compact_threshold,
            s.updated_at_ms,
            a.definition_json,
            {reasoning_col},
            {model_override_col},
            COALESCE(s.usage_json, a.usage_json),
            CASE
                WHEN a.context_json IS NULL THEN NULL
                WHEN json_valid(a.context_json) AND json_type(a.context_json, '$.blocks') = 'array'
                    THEN json_array_length(a.context_json, '$.blocks')
                ELSE -1
            END,
            CASE
                WHEN a.history_index_json IS NULL THEN 1
                WHEN json_valid(a.history_index_json) AND json_type(a.history_index_json) = 'array'
                    THEN 1
                ELSE 0
            END,
            length(CAST(s.policy_json AS BLOB))
                + COALESCE(length(CAST(a.definition_json AS BLOB)), 0)
                + COALESCE(length(CAST(a.context_json AS BLOB)), 0)
                + COALESCE(length(CAST(a.history_index_json AS BLOB)), 0)
                + COALESCE(length(CAST({model_override_col} AS BLOB)), 0)
                + COALESCE(length(CAST(COALESCE(s.usage_json, a.usage_json) AS BLOB)), 0)
         FROM sessions s
         LEFT JOIN agents a
           ON s.session_id = a.session_id
          AND s.entry_agent_id = a.agent_id{where_part}{order_part}"
    )
}

pub(crate) fn decode_session_summary_row(
    row: RawSessionSummaryRow,
    expected_id: &str,
) -> Result<SavedSessionSummary, StoreError> {
    if row.session_id != expected_id {
        return Err(StoreError::IdentityMismatch {
            expected: expected_id.into(),
            actual: row.session_id,
        });
    }
    let policy: StoredSessionPolicy = serde_json::from_str(&row.policy_json)?;
    if policy.format != RECORD_FORMAT {
        return Err(StoreError::UnsupportedFormat(policy.format));
    }

    let definition_json = row.definition_json.ok_or_else(|| {
        StoreError::InvalidDatabase(format!(
            "missing entry agent row for session {}",
            row.session_id
        ))
    })?;
    let raw_block_count = row.context_block_count.ok_or_else(|| {
        StoreError::InvalidDatabase(format!(
            "missing context for entry agent of session {}",
            row.session_id
        ))
    })?;
    if raw_block_count < 0 || row.history_valid == 0 {
        let json_err = serde_json::from_str::<serde_json::Value>("!").unwrap_err();
        return Err(StoreError::Json(json_err.into()));
    }
    let block_count = usize::try_from(raw_block_count)
        .map_err(|_| StoreError::InvalidDatabase("context block count overflows usize".into()))?;
    let total_bytes = usize::try_from(row.total_bytes).map_err(|_| StoreError::RecordTooLarge {
        limit: MAX_RECORD_BYTES,
    })?;
    if total_bytes > MAX_RECORD_BYTES {
        return Err(StoreError::RecordTooLarge {
            limit: MAX_RECORD_BYTES,
        });
    }

    let scalars = validate_scalar_columns(
        row.revision,
        row.updated_at_ms,
        row.permission_mode.as_deref(),
        row.auto_compact,
        row.compact_threshold,
    )?;
    if let Some(threshold) = scalars.compact_threshold
        && !(MIN_COMPACT_THRESHOLD..=MAX_COMPACT_THRESHOLD).contains(&threshold)
    {
        return Err(StoreError::Definition(std::sync::Arc::new(
            DefinitionError::InvalidCompactThreshold,
        )));
    }
    if let Some(effort) = &row.reasoning_effort {
        validate_reasoning_effort(effort)
            .map_err(|e| StoreError::Definition(std::sync::Arc::new(e)))?;
    }

    let definition: SessionDefinition = serde_json::from_str(&definition_json)?;
    definition
        .validate()
        .map_err(|e| StoreError::Definition(std::sync::Arc::new(e)))?;
    if !(MIN_COMPACT_THRESHOLD..=MAX_COMPACT_THRESHOLD).contains(&definition.compact_threshold) {
        return Err(StoreError::Definition(std::sync::Arc::new(
            DefinitionError::InvalidCompactThreshold,
        )));
    }
    let model_override: Option<SessionModelOverride> = row
        .model_override_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    if let Some(override_cfg) = &model_override {
        override_cfg
            .validate()
            .map_err(|e| StoreError::Definition(std::sync::Arc::new(e)))?;
    }
    if let Some(usage) = row
        .usage_json
        .as_deref()
        .map(serde_json::from_str::<WireSessionUsage>)
        .transpose()?
    {
        usage.validate()?;
    }

    Ok(SavedSessionSummary {
        definition,
        model_override,
        revision: scalars.revision,
        block_count,
        title: row.title,
        created_at_ms: tars_kernel::time::created_at_from_id(expected_id),
        updated_at_ms: scalars.updated_at_ms,
    })
}

struct ValidatedScalarColumns {
    revision: u64,
    updated_at_ms: u64,
    permission_mode: Option<PermissionMode>,
    auto_compact: Option<bool>,
    compact_threshold: Option<u8>,
}

fn validate_scalar_columns(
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
) -> Result<SavedSessionRecord, StoreError> {
    let policy: StoredSessionPolicy = serde_json::from_str(&row.policy_json)?;
    if policy.format != RECORD_FORMAT {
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

    let record = SavedSessionRecord {
        format: policy.format,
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
