//! Adapter exposing [`tars_execution::events::BackgroundTaskRegistry`] via [`tars_context::ports::ActiveTasksReader`].

use std::sync::Arc;
use tars_context::ports::ActiveTasksReader;
use tars_execution::events::{BackgroundTaskKind, BackgroundTaskRegistry};

/// Adapter exposing [`BackgroundTaskRegistry`] via [`ActiveTasksReader`].
pub(crate) struct ActiveTasksAdapter(pub(crate) Arc<BackgroundTaskRegistry>);

impl ActiveTasksReader for ActiveTasksAdapter {
    fn active_non_shell_tasks_for_owner(
        &self,
        owner_agent_id: Option<&str>,
    ) -> Vec<(String, String, String)> {
        self.0
            .snapshot()
            .into_iter()
            .filter(|snap| {
                snap.kind != BackgroundTaskKind::ShellCommand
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
