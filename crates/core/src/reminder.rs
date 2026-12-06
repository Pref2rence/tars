//! Runtime `<system-reminder>` primitives and session task-registry adapter.

use std::sync::Arc;
use tars_context::ports::ActiveTasksReader;

#[cfg(test)]
mod tests;

pub use tars_context::reminder::*;

/// Adapter exposing [`crate::events::BackgroundTaskRegistry`] via [`ActiveTasksReader`].
pub(crate) struct ActiveTasksAdapter(pub(crate) Arc<crate::events::BackgroundTaskRegistry>);

impl ActiveTasksReader for ActiveTasksAdapter {
    fn active_non_shell_tasks_for_owner(
        &self,
        owner_agent_id: Option<&str>,
    ) -> Vec<(String, String, String)> {
        self.0
            .snapshot()
            .into_iter()
            .filter(|snap| {
                snap.kind != crate::events::BackgroundTaskKind::ShellCommand
                    && !snap.status.is_terminal()
                    && owner_agent_id.is_none_or(|id| snap.owner_agent_id == id)
            })
            .map(|snap| {
                (
                    snap.task_id,
                    snap.kind.as_str().to_owned(),
                    snap.status.as_str().to_owned(),
                )
            })
            .collect()
    }
}
