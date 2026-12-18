use super::{
    Connection, ManagedSession, Result, Server, context, failed, invalid, s, tools::Updates,
};
use tars_catalog::commands::{CommandDiscovery, expand_command_template};

impl Server {
    async fn commands(&self, session: &ManagedSession) -> Result<CommandDiscovery> {
        let root = session
            .definition()
            .workspace_root
            .ok_or_else(|| failed("missing workspace"))?;
        let trusted = self
            .host()?
            .is_workspace_folder_trusted(&root)
            .await
            .unwrap_or(false);
        let config = self.config.config.config_dir().map(|dir| dir.to_owned());
        tokio::task::spawn_blocking(move || {
            CommandDiscovery::discover(config.as_deref(), Some(&root), trusted)
        })
        .await
        .map_err(|_| failed("command discovery failed"))
    }

    // New session IDs must be known to the editor before live notifications arrive.
    pub(super) async fn ready(&self, id: s::SessionId, cx: Connection) {
        let Ok(session) = self.session(&id) else {
            return;
        };
        let updates = Updates::new(cx, id);
        if let Some(usage) = context::usage(&session.managed) {
            let _ = updates.send(usage);
        }
        let Ok(found) = self.commands(&session.managed).await else {
            return;
        };
        if found.commands.is_empty() {
            return;
        }
        let commands = found
            .commands
            .into_values()
            .map(|cmd| {
                let mut item = s::AvailableCommand::new(
                    cmd.name,
                    cmd.description
                        .unwrap_or_else(|| "TARS custom prompt".into()),
                );
                if let Some(hint) = cmd.argument_hint {
                    item = item.input(s::AvailableCommandInput::Unstructured(
                        s::UnstructuredCommandInput::new(hint),
                    ));
                }
                item
            })
            .collect();
        // Discovery runs off-thread. Do not publish stale commands after close.
        let _active = session.active.lock().unwrap();
        if session.closing.is_cancelled() {
            return;
        }
        let _ = updates.send(s::SessionUpdate::AvailableCommandsUpdate(
            s::AvailableCommandsUpdate::new(commands),
        ));
    }

    pub(super) async fn expand(
        &self,
        session: &ManagedSession,
        blocks: &mut [s::ContentBlock],
    ) -> Result<()> {
        // Never parse resource names or attachments as command text. Recheck folder
        // trust on invocation, even if the editor cached an earlier command list.
        let Some(s::ContentBlock::Text(first)) = blocks.first_mut() else {
            return Ok(());
        };
        let Some(line) = first.text.strip_prefix('/') else {
            return Ok(());
        };
        let (name, args) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let found = self.commands(session).await?;
        let Some(cmd) = found.commands.get(name) else {
            return Ok(());
        };
        // Bound amplification from repeated positional or full-argument substitutions.
        if cmd.body.matches('$').count().saturating_mul(args.len()) > 8 * 1024 * 1024 {
            return Err(invalid("command expansion too large"));
        }
        let expanded = expand_command_template(&cmd.body, args);
        if expanded.trim().is_empty() {
            return Err(invalid("empty command expansion"));
        }
        first.text = expanded;
        Ok(())
    }
}
