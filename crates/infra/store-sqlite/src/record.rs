//! Wire record format validation, session metadata derivation, and usage wire codecs.

#[cfg(test)]
mod tests;

use crate::error::StoreError;
use causa::kernel::Context;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tars_context::compact::estimate::PromptUsageAnchor;
use tars_context::material::{decode_stored, validate_managed_references};
use tars_execution::usage::{
    CallCounts, CallUsage, LastCall, PurposeUsage, SessionUsage, UsagePurpose, UsageTotals,
    from_unix_millis, unix_millis,
};
use tars_kernel::definition::{
    DefinitionError, MAX_COMPACT_THRESHOLD, MIN_COMPACT_THRESHOLD, SessionDefinition,
    SessionModelOverride, validate_reasoning_effort,
};
use tars_kernel::history::{HistoryRecordEntry, validate_history_index};
use tars_kernel::policy::PermissionMode;
use tars_kernel::sources::is_synthetic_user_source;
use tars_kernel::time::{created_at_from_id, current_time_ms};
use uuid::Uuid;

/// Current session record wire format identifier.
pub const RECORD_FORMAT: &str = "tars-session-v2.4";

/// Check the format before decoding the fixed permission-bearing definition.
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

/// Full wire record; Context's deserializer rejects duplicate block IDs.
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

    /// Attach or clear the persisted prompt-size anchor on this saved record.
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

    /// Construct a validated session record without compaction history or usage.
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

    /// Construct a validated session record including compaction settings, history, and usage.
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

    /// Attach and validate a runtime `model_override` for this record, normalizing
    /// redundant overrides (matching the frozen definition with no profile) to `None`.
    pub fn with_model_override(
        mut self,
        override_cfg: Option<SessionModelOverride>,
    ) -> Result<Self, StoreError> {
        self.model_override = override_cfg.and_then(|cfg| cfg.normalized_against(&self.definition));
        self.validate(&self.conversation_id)?;
        Ok(self)
    }

    /// Attach and validate a runtime `reasoning_effort` override for this record.
    pub fn with_reasoning_effort(mut self, effort: Option<String>) -> Result<Self, StoreError> {
        let def_effort = self.effective_definition().reasoning_effort;
        self.reasoning_effort = effort.filter(|val| Some(val.as_str()) != def_effort.as_deref());
        self.validate(&self.conversation_id)?;
        Ok(self)
    }

    /// Verify record invariants, identity match, history index, and media/artifact references.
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
}

/// Longest auto-derived session title, in characters.
const MAX_TITLE_CHARS: usize = 80;

/// Maximum length of an explicit or derived session title, in Unicode scalar values.
pub const MAX_SESSION_TITLE_CHARS: usize = 160;

/// Validate and normalize an optional session title.
///
/// `None` explicitly clears the title. `Some(raw)` trims leading and trailing
/// whitespace and rejects empty strings, control characters (`char::is_control`),
/// or titles longer than [`MAX_SESSION_TITLE_CHARS`] Unicode scalar values.
pub fn validate_session_title(title: Option<&str>) -> Result<Option<String>, StoreError> {
    let Some(raw) = title else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidTitle(
            "session title must not be empty or blank".into(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(StoreError::InvalidTitle(
            "session title must not contain control characters".into(),
        ));
    }
    let char_count = trimmed.chars().count();
    if char_count > MAX_SESSION_TITLE_CHARS {
        return Err(StoreError::InvalidTitle(format!(
            "session title exceeds {MAX_SESSION_TITLE_CHARS} characters ({char_count})"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Derive `<source_title> (fork)` safely bounded to [`MAX_SESSION_TITLE_CHARS`].
pub fn derive_fork_title(source_title: Option<&str>) -> Option<String> {
    const SUFFIX: &str = " (fork)";
    let source = source_title?;
    let sanitized: String = source.trim().chars().filter(|c| !c.is_control()).collect();
    let sanitized = sanitized.trim();
    if sanitized.is_empty() {
        return None;
    }
    let max_prefix_chars = MAX_SESSION_TITLE_CHARS.saturating_sub(SUFFIX.chars().count());
    let prefix: String = sanitized.chars().take(max_prefix_chars).collect();
    Some(format!("{prefix}{SUFFIX}"))
}

/// Title and last-activity time of the last stored record of a session.
///
/// Session state keeps only stored values: they change when a record is
/// stored, never when a commit is merely prepared.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordMetadata {
    /// Stored title, if any.
    pub title: Option<String>,
    /// The stored Context had a user block, so the title is final, even
    /// when there is none.
    pub title_settled: bool,
    /// Stored last-activity time in Unix milliseconds.
    pub updated_at_ms: u64,
}

impl RecordMetadata {
    /// A session with no stored record yet; its last activity is its
    /// creation time when the id carries one.
    pub fn unsaved(conversation_id: &str) -> Self {
        Self {
            title: None,
            title_settled: false,
            updated_at_ms: created_at_from_id(conversation_id).unwrap_or(0),
        }
    }

    /// Values of a stored record.
    pub fn of(record: &SavedSessionRecord) -> Self {
        Self {
            title: record.title.clone(),
            title_settled: record.title.is_some() || first_user_parts(&record.context).is_some(),
            updated_at_ms: record.updated_at_ms,
        }
    }

    /// Title and last-activity time for the next record over `context`.
    /// `floor` is the time of a prepared commit the next one replaces, so
    /// the time never goes backwards even if that commit was stored.
    pub fn next(&self, context: &Context, floor: u64) -> (Option<String>, u64) {
        let title = if self.title_settled {
            self.title.clone()
        } else {
            first_user_parts(context).and_then(title_from_parts)
        };
        let updated_at_ms = current_time_ms().max(self.updated_at_ms).max(floor);
        (title, updated_at_ms)
    }
}

/// Content parts of the first real user message block, skipping synthetic host blocks.
fn first_user_parts(context: &Context) -> Option<&[causa::kernel::ContentPart]> {
    context.blocks().iter().find_map(|block| {
        if block
            .meta()
            .source
            .as_deref()
            .is_some_and(is_synthetic_user_source)
        {
            return None;
        }
        match block.content() {
            causa::kernel::BlockContent::Message {
                role: causa::kernel::Role::User,
                parts,
            } => Some(parts.as_slice()),
            _ => None,
        }
    })
}

/// The first non-blank line of the message text, with whitespace runs
/// collapsed to one space, cut to [`MAX_TITLE_CHARS`] characters.
fn title_from_parts(parts: &[causa::kernel::ContentPart]) -> Option<String> {
    let mut text = String::new();
    for part in parts {
        if let causa::kernel::ContentPart::Text(payload) = part {
            text.push_str(&payload.0);
        }
    }
    text.lines().find_map(|line| {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        (!collapsed.is_empty()).then(|| collapsed.chars().take(MAX_TITLE_CHARS).collect())
    })
}

/// Fixed before I/O and reused exactly on every retry/confirmation.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedCommit {
    /// Expected prior revision before this commit (`None` when creating a new session).
    pub expected_revision: Option<u64>,
    /// Validated session record payload to persist atomically.
    pub record: SavedSessionRecord,
}

impl PreparedCommit {
    /// Validate `record` against `expected_revision` and wrap as a commit payload.
    pub fn new(
        expected_revision: Option<u64>,
        record: SavedSessionRecord,
    ) -> Result<Self, StoreError> {
        if record.revision != successor(expected_revision)? {
            return Err(StoreError::InvalidRevision);
        }
        record.validate(&record.conversation_id)?;
        Ok(Self {
            expected_revision,
            record,
        })
    }

    /// Re-verify revision succession and identity ownership before applying to disk.
    pub fn validate(&self, identity: &str) -> Result<(), StoreError> {
        if self.record.revision != successor(self.expected_revision)? {
            return Err(StoreError::InvalidRevision);
        }
        self.record.validate(identity)
    }
}

/// Validate that `id` is a lowercase hyphenated canonical UUID string.
pub fn canonical_uuid(id: &str) -> Result<(), StoreError> {
    match Uuid::parse_str(id) {
        Ok(uuid) if uuid.hyphenated().to_string() == id => Ok(()),
        _ => Err(StoreError::InvalidIdentity(id.into())),
    }
}

fn successor(revision: Option<u64>) -> Result<u64, StoreError> {
    revision
        .unwrap_or(0)
        .checked_add(1)
        .filter(|_| revision != Some(0))
        .ok_or(StoreError::InvalidRevision)
}

/// Wire representation of a single model call's raw usage figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireCallUsage {
    /// Uncached input tokens.
    pub input_tokens: u64,
    /// Cached tokens read from prompt cache, or `None` if unreported (serialized as `null`).
    pub cache_read_tokens: Option<u64>,
    /// Tokens written to prompt cache, or `None` if unreported (serialized as `null`).
    pub cache_write_tokens: Option<u64>,
    /// Output tokens produced by the model.
    pub output_tokens: u64,
    /// Reasoning tokens, or `None` if unreported (serialized as `null`).
    pub reasoning_tokens: Option<u64>,
}

impl WireCallUsage {
    /// Convert from kernel [`CallUsage`].
    pub fn from_call_usage(usage: &CallUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            output_tokens: usage.output_tokens,
            reasoning_tokens: usage.reasoning_tokens,
        }
    }

    /// Convert to kernel [`CallUsage`].
    pub fn to_call_usage(self) -> CallUsage {
        CallUsage {
            input_tokens: self.input_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            output_tokens: self.output_tokens,
            reasoning_tokens: self.reasoning_tokens,
        }
    }
}

/// Wire representation of a model call purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireUsagePurpose {
    /// Regular conversation turn or tool round.
    Conversation,
    /// Context compaction summary generation.
    Compaction,
}

impl WireUsagePurpose {
    /// Convert from kernel [`UsagePurpose`].
    pub fn from_purpose(purpose: UsagePurpose) -> Self {
        match purpose {
            UsagePurpose::Conversation => Self::Conversation,
            UsagePurpose::Compaction => Self::Compaction,
        }
    }

    /// Convert to kernel [`UsagePurpose`].
    pub fn to_purpose(self) -> UsagePurpose {
        match self {
            Self::Conversation => UsagePurpose::Conversation,
            Self::Compaction => UsagePurpose::Compaction,
        }
    }
}

/// Wire representation of facts about the most recent successful model call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireLastCall {
    /// Purpose of the call (`conversation` or `compaction`).
    pub purpose: WireUsagePurpose,
    /// Raw usage reported by the provider, or `None` (serialized as `null`) if unreported.
    pub usage: Option<WireCallUsage>,
    /// Wall-clock timestamp when the call completed, as integer Unix milliseconds.
    pub timestamp_ms: u64,
}

impl WireLastCall {
    /// Convert from kernel [`LastCall`].
    pub fn from_last_call(last_call: &LastCall) -> Self {
        Self {
            purpose: WireUsagePurpose::from_purpose(last_call.purpose),
            usage: last_call.usage.as_ref().map(WireCallUsage::from_call_usage),
            timestamp_ms: unix_millis(last_call.timestamp),
        }
    }

    /// Convert to kernel [`LastCall`].
    pub fn to_last_call(self) -> LastCall {
        LastCall {
            purpose: self.purpose.to_purpose(),
            usage: self.usage.map(WireCallUsage::to_call_usage),
            // `validate` rejects times this platform cannot represent.
            timestamp: from_unix_millis(self.timestamp_ms).unwrap_or(UNIX_EPOCH),
        }
    }
}

/// Wire representation of call counts categorized by outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireCallCounts {
    /// Number of successful calls.
    pub succeeded: u64,
    /// Number of failed calls.
    pub failed: u64,
    /// Number of successful calls that did not report usage.
    pub unreported: u64,
}

impl WireCallCounts {
    /// Returns `true` when all counters are zero.
    pub fn is_empty(&self) -> bool {
        self.succeeded == 0 && self.failed == 0 && self.unreported == 0
    }

    /// Convert from kernel [`CallCounts`].
    pub fn from_call_counts(counts: &CallCounts) -> Self {
        Self {
            succeeded: counts.succeeded,
            failed: counts.failed,
            unreported: counts.unreported,
        }
    }

    /// Convert to kernel [`CallCounts`].
    pub fn to_call_counts(self) -> CallCounts {
        CallCounts {
            succeeded: self.succeeded,
            failed: self.failed,
            unreported: self.unreported,
        }
    }
}

/// Wire representation of aggregated token totals across model calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireUsageTotals {
    /// Total uncached input tokens across reported calls.
    pub input_tokens: u64,
    /// Total output tokens across reported calls.
    pub output_tokens: u64,
    /// Sum of reported cache read tokens.
    pub cache_read_tokens: u64,
    /// Number of successful calls where cache read tokens were not reported.
    pub cache_read_unreported: u64,
    /// Prompt total of the calls that did report cache read tokens.
    pub cache_read_reported_prompt_tokens: u64,
    /// Sum of reported cache write tokens.
    pub cache_write_tokens: u64,
    /// Number of successful calls where cache write tokens were not reported.
    pub cache_write_unreported: u64,
    /// Sum of reported reasoning tokens.
    pub reasoning_tokens: u64,
    /// Number of successful calls where reasoning tokens were not reported.
    pub reasoning_unreported: u64,
}

impl WireUsageTotals {
    /// Returns `true` when every token counter is zero.
    pub fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_read_unreported == 0
            && self.cache_read_reported_prompt_tokens == 0
            && self.cache_write_tokens == 0
            && self.cache_write_unreported == 0
            && self.reasoning_tokens == 0
            && self.reasoning_unreported == 0
    }

    /// Convert from kernel [`UsageTotals`].
    pub fn from_usage_totals(totals: &UsageTotals) -> Self {
        Self {
            input_tokens: totals.input_tokens,
            output_tokens: totals.output_tokens,
            cache_read_tokens: totals.cache_read_tokens,
            cache_read_unreported: totals.cache_read_unreported,
            cache_read_reported_prompt_tokens: totals.cache_read_reported_prompt_tokens,
            cache_write_tokens: totals.cache_write_tokens,
            cache_write_unreported: totals.cache_write_unreported,
            reasoning_tokens: totals.reasoning_tokens,
            reasoning_unreported: totals.reasoning_unreported,
        }
    }

    /// Convert to kernel [`UsageTotals`].
    pub fn to_usage_totals(self) -> UsageTotals {
        UsageTotals {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_read_unreported: self.cache_read_unreported,
            cache_read_reported_prompt_tokens: self.cache_read_reported_prompt_tokens,
            cache_write_tokens: self.cache_write_tokens,
            cache_write_unreported: self.cache_write_unreported,
            reasoning_tokens: self.reasoning_tokens,
            reasoning_unreported: self.reasoning_unreported,
        }
    }
}

/// Wire representation of combined call counts and token totals for a single purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WirePurposeUsage {
    /// Call counts.
    #[serde(default)]
    pub calls: WireCallCounts,
    /// Token totals.
    #[serde(default)]
    pub tokens: WireUsageTotals,
}

impl WirePurposeUsage {
    /// Returns `true` when calls and token totals are zero.
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty() && self.tokens.is_empty()
    }

    /// Convert from kernel [`PurposeUsage`].
    pub fn from_purpose_usage(purpose: &PurposeUsage) -> Self {
        Self {
            calls: WireCallCounts::from_call_counts(&purpose.calls),
            tokens: WireUsageTotals::from_usage_totals(&purpose.tokens),
        }
    }

    /// Convert to kernel [`PurposeUsage`].
    pub fn to_purpose_usage(self) -> PurposeUsage {
        PurposeUsage {
            calls: self.calls.to_call_counts(),
            tokens: self.tokens.to_usage_totals(),
        }
    }
}

/// Wire representation of a persisted prompt-size anchor for accurate context
/// estimation across session reopen and inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WirePromptAnchor {
    /// Upstream-reported prompt tokens for the anchored round.
    pub prompt_tokens: u64,
    /// Serialized Context byte size prepared for the anchored round.
    pub prepared_bytes: u64,
}

impl WirePromptAnchor {
    /// Convert from domain [`PromptUsageAnchor`].
    pub fn from_anchor(anchor: PromptUsageAnchor) -> Self {
        Self {
            prompt_tokens: anchor.prompt_tokens,
            prepared_bytes: anchor.prepared_bytes,
        }
    }

    /// Convert to domain [`PromptUsageAnchor`].
    pub fn to_anchor(self) -> PromptUsageAnchor {
        PromptUsageAnchor {
            prompt_tokens: self.prompt_tokens,
            prepared_bytes: self.prepared_bytes,
        }
    }
}

/// Persistent wire format for cumulative session-wide model usage.
///
/// Serialized only when at least one usage metric is non-zero, `last_call` is
/// present, or `prompt_anchor` is present. Omitted on new sessions and when no
/// calls have occurred.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireSessionUsage {
    /// Cumulative call counts and token totals for conversation turns.
    #[serde(default)]
    pub conversation: WirePurposeUsage,
    /// Cumulative call counts and token totals for compaction summaries.
    #[serde(default)]
    pub compaction: WirePurposeUsage,
    /// Number of works that entered the runner (`WorkResult::Run(_)`).
    #[serde(default)]
    pub input_rounds: u64,
    /// Facts about the most recent successful model call, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_call: Option<WireLastCall>,
    /// Paired upstream prompt size and serialized context byte size for reopen calibration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_anchor: Option<WirePromptAnchor>,
}

impl WireSessionUsage {
    /// Returns `true` when all counters, rounds, `last_call`, and `prompt_anchor` are unset.
    pub fn is_empty(&self) -> bool {
        self.conversation.is_empty()
            && self.compaction.is_empty()
            && self.input_rounds == 0
            && self.last_call.is_none()
            && self.prompt_anchor.is_none()
    }

    /// Reject a last-call time this platform cannot represent.
    pub fn validate(&self) -> Result<(), StoreError> {
        match self.last_call {
            Some(last) if from_unix_millis(last.timestamp_ms).is_none() => {
                Err(StoreError::InvalidUsage(format!(
                    "last call time {} ms is out of range",
                    last.timestamp_ms
                )))
            }
            _ => Ok(()),
        }
    }

    /// Convert from kernel [`SessionUsage`] without a prompt-size anchor.
    pub fn from_session_usage(usage: &SessionUsage) -> Self {
        Self::from_session_usage_with_anchor(usage, None)
    }

    /// Convert from kernel [`SessionUsage`] with an optional calibrated prompt-size anchor.
    pub fn from_session_usage_with_anchor(
        usage: &SessionUsage,
        anchor: Option<PromptUsageAnchor>,
    ) -> Self {
        Self {
            conversation: WirePurposeUsage::from_purpose_usage(&usage.conversation),
            compaction: WirePurposeUsage::from_purpose_usage(&usage.compaction),
            input_rounds: usage.input_rounds,
            last_call: usage.last_call.as_ref().map(WireLastCall::from_last_call),
            prompt_anchor: anchor.map(WirePromptAnchor::from_anchor),
        }
    }

    /// Return the decoded calibrated prompt-size anchor, if present.
    pub fn prompt_anchor(&self) -> Option<PromptUsageAnchor> {
        self.prompt_anchor.map(WirePromptAnchor::to_anchor)
    }

    /// Convert to kernel [`SessionUsage`].
    pub fn to_session_usage(&self) -> SessionUsage {
        SessionUsage {
            conversation: self.conversation.to_purpose_usage(),
            compaction: self.compaction.to_purpose_usage(),
            input_rounds: self.input_rounds,
            last_call: self.last_call.map(WireLastCall::to_last_call),
        }
    }
}
