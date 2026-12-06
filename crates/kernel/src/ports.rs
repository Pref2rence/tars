//! Kernel-level port traits enabling dependency inversion from domain contexts to application wiring.

use crate::definition::{SessionDefinition, SessionModelOverride};

/// Read-only view of the live effective model configuration for an agent unit.
///
/// Implemented by the assembly layer's `RuntimeModelSlot` so runtime reminders
/// and prompt preparation inspect active model overrides without depending on
/// `tars-app`.
pub trait EffectiveModelReader: Send + Sync {
    /// Return the current effective [`SessionDefinition`] after applying any runtime model override.
    fn effective_definition(&self) -> SessionDefinition;

    /// Return the active [`SessionModelOverride`], if a runtime model switch occurred.
    fn model_override(&self) -> Option<SessionModelOverride>;
}
