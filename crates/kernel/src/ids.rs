//! Shared foundational identifiers, references, and external-tool source selectors.

use causa::kernel::{BlockId, TurnId};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

/// Application-supplied conversation identity; this is not an access credential.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct ConversationId(String);

impl ConversationId {
    /// Read the application's identity verbatim.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for ConversationId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for ConversationId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Explicit bounds for retained records and each accepted work's lifetime.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Maximum retained active and terminal records; zero rejects new work.
    pub retained_work_capacity: usize,
    /// Deadline measured from admission, including assembly, or no deadline.
    pub work_timeout: Option<Duration>,
}

/// A retained work's identity, scoped to its conversation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkRef {
    /// Conversation supplied to the owning session.
    pub conversation_id: ConversationId,
    /// Independently allocated UUIDv7 execution identity.
    pub turn_id: TurnId,
}

/// Origin metadata identifying the agent and operation that initiated an approval request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalOrigin {
    /// Canonical identifier of the agent requesting confirmation.
    pub agent_id: String,
    /// Display name of the agent requesting confirmation.
    pub agent_name: String,
    /// Canonical identifier of the operation requesting confirmation.
    pub operation_id: String,
}

impl ApprovalOrigin {
    /// Construct an explicit approval origin.
    pub fn new(
        agent_id: impl Into<String>,
        agent_name: impl Into<String>,
        operation_id: impl Into<String>,
    ) -> Self {
        Self {
            agent_id: agent_id.into(),
            agent_name: agent_name.into(),
            operation_id: operation_id.into(),
        }
    }

    /// Derive default origin metadata from a single-agent [`WorkRef`].
    pub fn for_work(work: &WorkRef) -> Self {
        Self {
            agent_id: work.conversation_id.as_str().to_owned(),
            agent_name: "main".to_owned(),
            operation_id: work.turn_id.0.clone(),
        }
    }
}

/// Where the configured `rg` executable comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ToolSource {
    /// Prefer a valid SHA-256-verified managed copy; otherwise fall back to a
    /// compatible `rg >= 14` on `PATH`, or offer managed installation.
    #[default]
    Auto,
    /// The copy TARS installs under the user TARS directory, pinned by SHA-256.
    Managed,
    /// The first `rg` found on `PATH` when TARS starts.
    System,
    /// An absolute path written in `[external_tools]`.
    Path(PathBuf),
}

impl ToolSource {
    /// Parse one `[external_tools] rg` value.
    pub fn parse(value: &str) -> Result<Self, ToolSourceError> {
        let value = value.trim();
        match value {
            "auto" => Ok(Self::Auto),
            "managed" => Ok(Self::Managed),
            "system" => Ok(Self::System),
            path if !path.is_empty() && Path::new(path).is_absolute() => {
                Ok(Self::Path(PathBuf::from(path)))
            }
            _ => Err(ToolSourceError),
        }
    }

    /// Stable source name used by status output and `--json`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Managed => "managed",
            Self::System => "system",
            Self::Path(_) => "path",
        }
    }
}

impl std::fmt::Display for ToolSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => formatter.write_str("auto"),
            Self::Managed => formatter.write_str("managed"),
            Self::System => formatter.write_str("system"),
            Self::Path(path) => write!(formatter, "{}", path.display()),
        }
    }
}

/// Why an `[external_tools] rg` value is not a usable source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("must be \"auto\", \"managed\", \"system\", or an absolute path")]
pub struct ToolSourceError;

/// Prefix identifying spilled tool output artifact references.
pub const ARTIFACT_ID_PREFIX: &str = "artifact:";

/// Prefix for content-addressed managed image references.
pub const MEDIA_REF_PREFIX: &str = "media:sha256:";

/// Returns whether `s` is a canonical lowercase hyphenated UUID.
pub fn is_canonical_uuid(s: &str) -> bool {
    match uuid::Uuid::parse_str(s) {
        Ok(uuid) => uuid.hyphenated().to_string() == s,
        Err(_) => false,
    }
}

/// Parse a history artifact ID in `<record id>/<block id>` format.
///
/// Both IDs must be canonical lowercase hyphenated UUIDs.
pub fn parse_artifact_id(id: &str) -> Result<(&str, BlockId), &'static str> {
    let Some((record_id, block_id)) = id.split_once('/') else {
        return Err("artifact id must be in the form <record id>/<block id>");
    };
    if !is_canonical_uuid(record_id) {
        return Err("record id is not a canonical UUID");
    }
    match uuid::Uuid::parse_str(block_id) {
        Ok(uuid) if uuid.hyphenated().to_string() == block_id => {
            Ok((record_id, BlockId::new(uuid)))
        }
        _ => Err("block id is not a canonical UUID"),
    }
}

/// Parse a spilled tool-output artifact ID in `artifact:<artifact id>` format.
///
/// The artifact ID must be a canonical lowercase hyphenated UUID.
pub fn parse_spilled_artifact_id(id: &str) -> Result<&str, &'static str> {
    let Some(artifact_id) = id.strip_prefix(ARTIFACT_ID_PREFIX) else {
        return Err("spilled artifact id must start with 'artifact:'");
    };
    if !is_canonical_uuid(artifact_id) {
        return Err("artifact id is not a canonical UUID");
    }
    Ok(artifact_id)
}

/// Extract the 64-character lowercase SHA-256 hex digest from a `media:sha256:<hex>` reference.
pub fn parse_managed_media_sha256(reference: &str) -> Option<&str> {
    let hex = reference.strip_prefix(MEDIA_REF_PREFIX)?;
    if hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Some(hex)
    } else {
        None
    }
}

/// Return whether `reference` is a canonical `media:sha256:<64hex>` reference.
pub fn is_managed_media_ref(reference: &str) -> bool {
    parse_managed_media_sha256(reference).is_some()
}

/// Error returned when parsing an unrecognized [`AgentInteraction`] string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown agent interaction: '{0}' (expected 'single_work' or 'reusable')")]
pub struct ParseAgentInteractionError(pub String);

/// Interaction lifetime policy of a session agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentInteraction {
    /// Agent accepts a single initial operation and does not accept follow-up `message_agent` calls.
    SingleWork,
    /// Agent retains its context and can accept follow-up `message_agent` operations when idle.
    Reusable,
}

impl AgentInteraction {
    /// Canonical `snake_case` database and wire representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SingleWork => "single_work",
            Self::Reusable => "reusable",
        }
    }
}

impl fmt::Display for AgentInteraction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentInteraction {
    type Err = ParseAgentInteractionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "single_work" => Ok(Self::SingleWork),
            "reusable" => Ok(Self::Reusable),
            other => Err(ParseAgentInteractionError(other.to_owned())),
        }
    }
}
