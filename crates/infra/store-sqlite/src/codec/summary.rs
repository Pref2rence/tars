//! Lightweight SQLite session summary query builder and row decoder.

use super::{
    CANONICAL_POLICY_FORMAT, MAX_RECORD_BYTES, StoredSessionPolicy, validate_scalar_columns,
};
use crate::error::StoreError;
use crate::record::WireSessionUsage;
use rusqlite::Row;
use tars_kernel::definition::{
    DefinitionError, MAX_COMPACT_THRESHOLD, MIN_COMPACT_THRESHOLD, SavedSessionSummary,
    SessionDefinition, SessionModelOverride, validate_reasoning_effort,
};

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
    if policy.format != CANONICAL_POLICY_FORMAT {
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
