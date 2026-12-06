//! Pure conversation material contracts: reference validation, history detachment,
//! error taxonomy, and legacy storage vocabulary normalization.

use causa::kernel::BlockId;
use std::io;

/// Validation and detachment helpers for external material and history references.
pub mod references;
/// Legacy storage vocabulary normalization for Context deserialization.
pub mod vocabulary;

pub use references::{
    DETACHED_HISTORY_NOTE, MaterialReference, ReferenceValidator, detach_history_references,
    indexed as is_history_reference, is_spilled_artifact, validate, validate_managed_references,
    validate_with_history,
};
pub use vocabulary::decode as decode_stored;

/// A file, Context validation, or external-reference failure.
#[derive(Debug, thiserror::Error)]
pub enum MaterialError {
    /// Reading, writing or replacing a file failed.
    #[error("material file I/O failed: {0}")]
    Io(#[from] io::Error),
    /// The JSON is invalid, or imported block identities violate Context rules.
    #[error("invalid material data: {0}")]
    Json(#[from] serde_json::Error),
    /// A session envelope is unsupported or has invalid stored identities.
    #[error("invalid session material envelope: {0}")]
    SessionEnvelope(&'static str),
    /// Material/session import exceeds the bounded input size.
    #[error("material import exceeds 64 MiB")]
    TooLarge,
    /// An asset cannot be considered readable without application validation.
    #[error("external reference validation required for block {block_id:?}")]
    ReferenceValidationRequired {
        /// Block containing the unvalidated reference.
        block_id: BlockId,
    },
    /// The application could not read a required media or artifact reference.
    #[error("external reference unavailable for block {block_id:?}: {source}")]
    ReferenceUnavailable {
        /// Block containing the unreadable reference.
        block_id: BlockId,
        /// Original validation error, available without parsing display text.
        #[source]
        source: io::Error,
    },
}
