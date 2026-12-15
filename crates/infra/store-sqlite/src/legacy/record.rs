//! Legacy `tars-session-v2.4` JSON file wire record and decoder (anti-corruption layer).

use crate::error::StoreError;
use crate::record::{
    StoredSessionSnapshot, WirePromptAnchor, WireSessionUsage, canonical_uuid, successor,
};
use causa::kernel::Context;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tars_context::compact::estimate::PromptUsageAnchor;
use tars_context::material::{decode_stored, validate_managed_references};
use tars_execution::usage::SessionUsage;
use tars_kernel::definition::{
    DefinitionError, MAX_COMPACT_THRESHOLD, MIN_COMPACT_THRESHOLD, SessionDefinition,
    SessionModelOverride, validate_reasoning_effort,
};
use tars_kernel::history::{HistoryRecordEntry, validate_history_index};
use tars_kernel::policy::PermissionMode;

/// Legacy single-file session record wire format identifier (`tars-session-v2.4`).
pub const RECORD_FORMAT: &str = "tars-session-v2.4";

/// Check the format header before decoding a legacy `tars-session-v2.4` JSON payload.
pub fn decode(bytes: &[u8], identity: &str) -> Result<SavedSessionRecord, StoreError> {
    #[derive(Deserialize)]
    struct Format {
        format: String,
    }
    let format: Format = serde_json::from_slice(bytes)?;
    if format.format != RECORD_FORMAT {
        return Err(StoreError::UnsupportedFormat(format.format));
    }
    let record: SavedSessionRecord = decode_stored(bytes)?;
    record.validate(identity)?;
    Ok(record)
}

/// Legacy `tars-session-v2.4` single-file JSON record retained strictly in the
/// anti-corruption layer for `import-legacy` and offline material extraction.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedSessionRecord {
    /// Wire format version string (expected [`RECORD_FORMAT`]).
    pub format: String,
    /// Canonical session conversation UUID.
    pub conversation_id: String,
    /// Monotonic optimistic-concurrency revision starting at `1`.
    pub revision: u64,
    /// Canonical UUID of the last committed transaction.
    pub last_commit_id: String,
    /// Immutable execution choices frozen when the session opened.
    pub definition: SessionDefinition,
    /// Persisted Causa `Context`.
    pub context: Context,
    /// Derived or explicit human-readable session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Last-activity timestamp in Unix epoch milliseconds.
    pub updated_at_ms: u64,
    /// Active runtime permission mode when differing from the definition default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// Running automatic-compaction switch when it differs from the definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<bool>,
    /// Running trigger percentage when it differs from the definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_threshold: Option<u8>,
    /// Running reasoning-effort override when it differs from the definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Runtime model/profile override when switched from the frozen definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<SessionModelOverride>,
    /// Replaced conversation segments, in creation order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryRecordEntry>,
    /// Cumulative session model usage, omitted when zero or untracked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<WireSessionUsage>,
}

impl PartialEq for SavedSessionRecord {
    fn eq(&self, other: &Self) -> bool {
        self.format == other.format
            && self.conversation_id == other.conversation_id
            && self.revision == other.revision
            && self.last_commit_id == other.last_commit_id
            && self.definition == other.definition
            && self.context.blocks() == other.context.blocks()
            && self.title == other.title
            && self.updated_at_ms == other.updated_at_ms
            && self.permission_mode == other.permission_mode
            && self.auto_compact == other.auto_compact
            && self.compact_threshold == other.compact_threshold
            && self.reasoning_effort == other.reasoning_effort
            && self.model_override == other.model_override
            && self.history == other.history
            && self.usage == other.usage
    }
}

impl SavedSessionRecord {
    /// Return the session's cumulative usage statistics, or zero totals if omitted.
    pub fn session_usage(&self) -> SessionUsage {
        self.usage
            .as_ref()
            .map(WireSessionUsage::to_session_usage)
            .unwrap_or_default()
    }

    /// Return the persisted prompt-size anchor recorded with usage, if any.
    pub fn prompt_anchor(&self) -> Option<PromptUsageAnchor> {
        self.usage
            .as_ref()
            .and_then(WireSessionUsage::prompt_anchor)
    }

    /// Attach or clear the persisted prompt-size anchor on this legacy record.
    pub fn with_prompt_anchor(mut self, anchor: Option<PromptUsageAnchor>) -> Self {
        let wire_anchor = anchor.map(WirePromptAnchor::from_anchor);
        match (&mut self.usage, wire_anchor) {
            (Some(usage), anchor) => {
                usage.prompt_anchor = anchor;
                if usage.is_empty() {
                    self.usage = None;
                }
            }
            (None, Some(anchor)) => {
                self.usage = Some(WireSessionUsage {
                    prompt_anchor: Some(anchor),
                    ..WireSessionUsage::default()
                });
            }
            (None, None) => {}
        }
        self
    }

    /// Construct a validated legacy v2.4 session record without compaction history or usage.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        conversation_id: String,
        last_commit_id: String,
        expected_revision: Option<u64>,
        definition: SessionDefinition,
        context: Context,
        current_mode: Option<PermissionMode>,
        title: Option<String>,
        updated_at_ms: u64,
    ) -> Result<Self, StoreError> {
        Self::new_with_compaction(
            conversation_id,
            last_commit_id,
            expected_revision,
            definition,
            context,
            current_mode,
            None,
            None,
            Vec::new(),
            None,
            title,
            updated_at_ms,
        )
    }

    /// Construct a validated legacy v2.4 session record including compaction settings, history, and usage.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_compaction(
        conversation_id: String,
        last_commit_id: String,
        expected_revision: Option<u64>,
        definition: SessionDefinition,
        context: Context,
        current_mode: Option<PermissionMode>,
        auto_compact: Option<bool>,
        compact_threshold: Option<u8>,
        history: Vec<HistoryRecordEntry>,
        usage: Option<SessionUsage>,
        title: Option<String>,
        updated_at_ms: u64,
    ) -> Result<Self, StoreError> {
        let initial_mode = definition.initial_permission_mode();
        let permission_mode = current_mode.filter(|&mode| mode != initial_mode);
        let usage = usage
            .map(|u| WireSessionUsage::from_session_usage(&u))
            .filter(|u| !u.is_empty());
        let record = Self {
            format: RECORD_FORMAT.into(),
            conversation_id,
            revision: successor(expected_revision)?,
            last_commit_id,
            definition,
            context,
            title,
            updated_at_ms,
            permission_mode,
            auto_compact,
            compact_threshold,
            reasoning_effort: None,
            model_override: None,
            history,
            usage,
        };
        record.validate(&record.conversation_id)?;
        Ok(record)
    }

    /// Effective execution definition with any persisted `model_override` applied.
    pub fn effective_definition(&self) -> SessionDefinition {
        self.definition
            .with_model_override(self.model_override.as_ref())
    }

    /// Attach and validate a runtime `model_override` for this legacy record.
    pub fn with_model_override(
        mut self,
        override_cfg: Option<SessionModelOverride>,
    ) -> Result<Self, StoreError> {
        self.model_override = override_cfg.and_then(|cfg| cfg.normalized_against(&self.definition));
        self.validate(&self.conversation_id)?;
        Ok(self)
    }

    /// Attach and validate a runtime `reasoning_effort` override for this legacy record.
    pub fn with_reasoning_effort(mut self, effort: Option<String>) -> Result<Self, StoreError> {
        let def_effort = self.effective_definition().reasoning_effort;
        self.reasoning_effort = effort.filter(|val| Some(val.as_str()) != def_effort.as_deref());
        self.validate(&self.conversation_id)?;
        Ok(self)
    }

    /// Verify v2.4 format header, identity match, history index, and media/artifact references.
    pub fn validate(&self, identity: &str) -> Result<(), StoreError> {
        if self.format != RECORD_FORMAT {
            return Err(StoreError::UnsupportedFormat(self.format.clone()));
        }
        canonical_uuid(&self.conversation_id)?;
        canonical_uuid(&self.last_commit_id)?;
        if self.conversation_id != identity {
            return Err(StoreError::IdentityMismatch {
                expected: identity.into(),
                actual: self.conversation_id.clone(),
            });
        }
        if self.revision == 0 {
            return Err(StoreError::InvalidRevision);
        }
        if let Some(usage) = &self.usage {
            usage.validate()?;
        }
        self.definition
            .validate()
            .map_err(|e| StoreError::Definition(Arc::new(e)))?;
        if !(MIN_COMPACT_THRESHOLD..=MAX_COMPACT_THRESHOLD)
            .contains(&self.definition.compact_threshold)
        {
            return Err(StoreError::Definition(Arc::new(
                DefinitionError::InvalidCompactThreshold,
            )));
        }
        if let Some(threshold) = self.compact_threshold
            && !(MIN_COMPACT_THRESHOLD..=MAX_COMPACT_THRESHOLD).contains(&threshold)
        {
            return Err(StoreError::Definition(Arc::new(
                DefinitionError::InvalidCompactThreshold,
            )));
        }
        if let Some(effort) = &self.reasoning_effort {
            validate_reasoning_effort(effort).map_err(|e| StoreError::Definition(Arc::new(e)))?;
        }
        if let Some(model_override) = &self.model_override {
            model_override
                .validate()
                .map_err(|e| StoreError::Definition(Arc::new(e)))?;
        }
        validate_history_index(&self.history).map_err(StoreError::InvalidHistory)?;
        validate_managed_references(&self.context, &self.history)
            .map_err(|e| StoreError::References(Arc::new(e)))
    }

    /// Project a normalized [`StoredSessionSnapshot`] into a legacy `v2.4` record envelope.
    pub fn from_snapshot(snapshot: StoredSessionSnapshot) -> Self {
        Self {
            format: RECORD_FORMAT.into(),
            conversation_id: snapshot.conversation_id,
            revision: snapshot.revision,
            last_commit_id: snapshot.last_commit_id,
            definition: snapshot.definition,
            context: snapshot.context,
            title: snapshot.title,
            updated_at_ms: snapshot.updated_at_ms,
            permission_mode: snapshot.permission_mode,
            auto_compact: snapshot.auto_compact,
            compact_threshold: snapshot.compact_threshold,
            reasoning_effort: snapshot.reasoning_effort,
            model_override: snapshot.model_override,
            history: snapshot.history,
            usage: snapshot.usage,
        }
    }

    /// Strip the legacy `v2.4` wire envelope into a normalized [`StoredSessionSnapshot`].
    pub(crate) fn into_snapshot(self) -> StoredSessionSnapshot {
        StoredSessionSnapshot {
            conversation_id: self.conversation_id,
            revision: self.revision,
            last_commit_id: self.last_commit_id,
            definition: self.definition,
            context: self.context,
            title: self.title,
            updated_at_ms: self.updated_at_ms,
            permission_mode: self.permission_mode,
            auto_compact: self.auto_compact,
            compact_threshold: self.compact_threshold,
            reasoning_effort: self.reasoning_effort,
            model_override: self.model_override,
            history: self.history,
            usage: self.usage,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tars_execution::usage::unix_millis;
    use uuid::Uuid;

    #[test]
    fn legacy_format_is_rejected_before_decoding_permission_fields() {
        let bytes = br#"{"format":"tars-session-v1","definition":{"tools":["execute_command"]}}"#;
        assert!(
            matches!(decode(bytes, "unused"), Err(StoreError::UnsupportedFormat(format)) if format == "tars-session-v1")
        );
    }

    #[test]
    fn legacy_v2_variants_are_rejected_with_unsupported_format() {
        for ver in [
            "tars-session-v2",
            "tars-session-v2.1",
            "tars-session-v2.2",
            "tars-session-v2.3",
        ] {
            let raw =
                format!(r#"{{"format":"{ver}","definition":{{"tools":["execute_command"]}}}}"#);
            match decode(raw.as_bytes(), "unused") {
                Err(StoreError::UnsupportedFormat(format)) => assert_eq!(format, ver),
                other => panic!("expected UnsupportedFormat for {ver}, got {other:?}"),
            }
            let msg = StoreError::UnsupportedFormat(ver.into()).to_string();
            assert!(msg.contains("expected tars-session-v2.4"));
            assert!(msg.contains("tars session export-materials"));
        }
    }

    #[test]
    fn record_without_usage_decodes_as_zero_totals() {
        let id = Uuid::now_v7().to_string();
        let commit = Uuid::now_v7().to_string();
        let raw = format!(
            r#"{{"format":"tars-session-v2.4","conversation_id":"{id}","revision":1,"last_commit_id":"{commit}","updated_at_ms":1000,"definition":{{"provider":"openai-chat","model":"legacy-model","endpoint":null,"credential":{{"environment":"PATH"}},"work_timeout_secs":null,"retained_work_capacity":16,"max_model_rounds":8,"max_tool_calls":0,"workspace_root":null,"tools":[],"tool_limits":{{"max_concurrent_operations":4,"call_timeout_secs":10,"max_output_bytes":65536,"max_directory_entries":200,"max_file_scan_bytes":2097152,"max_search_files":1000,"max_search_depth":32,"max_search_scan_bytes":8388608,"max_search_matches":200}}}},"context":{{"blocks":[]}}}}"#
        );
        let record = decode(raw.as_bytes(), &id).unwrap();
        assert_eq!(record.usage, None);
        assert_eq!(record.session_usage(), SessionUsage::default());
    }

    #[test]
    fn an_out_of_range_last_call_time_never_panics() {
        let id = Uuid::now_v7().to_string();
        let commit = Uuid::now_v7().to_string();
        let mut value: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"format":"tars-session-v2.4","conversation_id":"{id}","revision":1,"last_commit_id":"{commit}","updated_at_ms":1000,"definition":{{"provider":"openai-chat","model":"m","endpoint":null,"credential":{{"environment":"KEY"}},"work_timeout_secs":null,"retained_work_capacity":16,"max_model_rounds":8,"max_tool_calls":0,"workspace_root":null,"tools":[],"tool_limits":{{"max_concurrent_operations":4,"call_timeout_secs":10,"max_output_bytes":65536,"max_directory_entries":200,"max_file_scan_bytes":2097152,"max_search_files":1000,"max_search_depth":32,"max_search_scan_bytes":8388608,"max_search_matches":200}}}},"context":{{"blocks":[]}}}}"#
        ))
        .unwrap();
        let mut usage = serde_json::to_value(WireSessionUsage::from_session_usage(
            &SessionUsage::default(),
        ))
        .unwrap();
        usage["last_call"] = serde_json::json!({
            "purpose": "conversation",
            "usage": null,
            "timestamp_ms": u64::MAX,
        });
        value["usage"] = usage;
        let bytes = serde_json::to_vec(&value).unwrap();
        match decode(&bytes, &id) {
            Ok(record) => {
                let last = record.session_usage().last_call.unwrap();
                assert_eq!(unix_millis(last.timestamp), u64::MAX);
            }
            Err(error) => assert!(matches!(error, StoreError::InvalidUsage(_)), "{error:?}"),
        }
    }
}
