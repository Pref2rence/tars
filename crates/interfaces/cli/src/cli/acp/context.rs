use super::{ManagedSession, Result, s, tools::Updates};
use s::{CompactionStatus as Status, SessionUpdate as Update};
use tars_kernel::history::CompactionProgress as Event;

pub(super) fn usage(session: &ManagedSession) -> Option<Update> {
    // Skip the context snapshot entirely when the window is unknown.
    session.compaction_settings()?.context_window?;
    let usage = session.context_usage()?;
    Some(Update::UsageUpdate(s::UsageUpdate::new(
        usage.estimate_tokens,
        usage.context_window?,
    )))
}

#[derive(Clone, Copy, Default)]
pub(super) struct Capabilities {
    pub(super) runtime: bool,
    pub(super) activity: bool,
    pub(super) agents: bool,
    pub(super) client_images: bool,
    pub(super) workspace_trust: bool,
    compaction: bool,
    notices: bool,
}

impl From<Option<s::ClientSessionCapabilities>> for Capabilities {
    fn from(value: Option<s::ClientSessionCapabilities>) -> Self {
        value.map_or_else(Self::default, |c| Self {
            runtime: false,
            activity: false,
            agents: false,
            client_images: false,
            workspace_trust: false,
            compaction: c.compaction.is_some(),
            notices: c.notices.is_some(),
        })
    }
}

pub(super) struct Progress {
    caps: Capabilities,
    pending: Option<String>,
}

impl Progress {
    pub(super) fn new(caps: Capabilities) -> Self {
        Self {
            caps,
            pending: None,
        }
    }

    pub(super) fn warn(&self, updates: &Updates, title: &str) -> Result<()> {
        if self.caps.notices {
            updates.send(Update::Notice(s::Notice::new(
                s::NoticeSeverity::Warning,
                title,
            )))?;
        }
        Ok(())
    }

    pub(super) fn report(&mut self, updates: &Updates, event: &Event) -> Result<()> {
        if let Event::Trimmed {
            before_tokens,
            after_tokens,
        } = event
        {
            let message = format!(
                "Request temporarily trimmed from {before_tokens} to {after_tokens} estimated tokens. Saved history is unchanged."
            );
            return self.warn(updates, &message);
        }
        if !self.caps.compaction {
            if matches!(event, Event::Abandoned { .. }) {
                self.warn(updates, "Context compaction could not finish")?;
            }
            return Ok(());
        }
        let fresh = || causa::runtime::new_block_id().0.to_string();
        let patch = match event {
            Event::Started { .. } => {
                self.finish(updates, false)?;
                let id = fresh();
                self.pending = Some(id.clone());
                s::CompactionUpdate::new(id, Status::InProgress)
            }
            Event::Finished { .. } => s::CompactionUpdate::new(
                self.pending.take().unwrap_or_else(fresh),
                Status::Completed,
            ),
            Event::MicroCompacted { .. } => s::CompactionUpdate::new(fresh(), Status::Completed),
            Event::Abandoned { reason, .. } => {
                s::CompactionUpdate::new(self.pending.take().unwrap_or_else(fresh), Status::Failed)
                    .error(format!("Compaction stopped: {}", reason.name()))
            }
            Event::Trimmed { .. } => unreachable!(),
        };
        updates.send(Update::CompactionUpdate(patch))
    }

    pub(super) fn finish(&mut self, updates: &Updates, cancelled: bool) -> Result<()> {
        if let Some(id) = self.pending.take() {
            let status = if cancelled {
                Status::Cancelled
            } else {
                Status::Failed
            };
            updates.send(Update::CompactionUpdate(s::CompactionUpdate::new(
                id, status,
            )))?;
        }
        Ok(())
    }
}
