//! Binding workspace handles, command/search sandboxes, and [`WorkspaceTools`].

use super::gateway::AssemblyError;
use crate::definition::{CommandSettings, SessionDefinition};
use crate::external_tools::ExternalTools;
use crate::tools::{ToolResources, WorkspaceTools};
use crate::workspace::Workspace;
use std::path::Path;
use std::sync::Arc;

pub(crate) struct BoundWorkspaceTools {
    pub(crate) workspace_tools: Option<Arc<WorkspaceTools>>,
    pub(crate) command_status: Option<crate::sandbox::SandboxStatus>,
    pub(crate) lazy_sandbox: Option<crate::sandbox::LazySandbox>,
    pub(crate) search_runtime: Option<Arc<crate::tools::SearchRuntime>>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn bind_workspace_tools(
    definition: &SessionDefinition,
    command_settings: Option<CommandSettings>,
    tools: Arc<ToolResources>,
    storage: Option<&Path>,
    external_tools: Option<&ExternalTools>,
    shared_sandbox: Option<crate::sandbox::LazySandbox>,
    media_vault: Option<Arc<crate::media::MediaVault>>,
    background_shells: Option<Arc<crate::tools::BackgroundShellRegistry>>,
    effective_agent_id: &str,
    allow_unavailable_command: bool,
    #[cfg(test)] command_sandbox: Option<
        Result<crate::sandbox::Sandbox, crate::sandbox::SandboxUnavailable>,
    >,
    #[cfg(test)] search_sandbox: Option<
        Result<crate::sandbox::Sandbox, crate::sandbox::SandboxUnavailable>,
    >,
) -> Result<BoundWorkspaceTools, AssemblyError> {
    if definition.tools.is_empty() {
        return Ok(BoundWorkspaceTools {
            workspace_tools: None,
            command_status: None,
            lazy_sandbox: None,
            search_runtime: None,
        });
    }

    let root = definition
        .workspace_root
        .as_deref()
        .expect("validated root");
    let mut command_status = None;
    // Bind the command runtime before opening the workspace: a platform
    // without a backend must fail creation with an error that names the
    // platform, not with a workspace error, and the workspace tools are
    // unavailable on those platforms anyway.
    #[cfg(test)]
    let command_injected = command_sandbox.is_some();
    let command = if let Some(settings) = command_settings {
        #[cfg(test)]
        let command = match command_sandbox {
            Some(sandbox) => crate::tools::CommandRuntime::bind_with_sandbox(
                root,
                settings,
                sandbox,
                storage.map(Path::to_path_buf),
            ),
            None => match shared_sandbox.clone() {
                Some(sandbox) => crate::tools::CommandRuntime::bind_with_shared_sandbox(
                    root,
                    settings,
                    sandbox,
                    storage.map(Path::to_path_buf),
                ),
                None => crate::tools::CommandRuntime::bind(
                    root,
                    settings,
                    storage.map(Path::to_path_buf),
                ),
            },
        };
        #[cfg(not(test))]
        let command = match shared_sandbox.clone() {
            Some(sandbox) => crate::tools::CommandRuntime::bind_with_shared_sandbox(
                root,
                settings,
                sandbox,
                storage.map(Path::to_path_buf),
            ),
            None => {
                crate::tools::CommandRuntime::bind(root, settings, storage.map(Path::to_path_buf))
            }
        };
        let command =
            command.map_err(|error| AssemblyError::CommandUnavailable(error.to_string()))?;
        // Creating a session fails closed without a backend; reopening may
        // keep the saved command tool and reject every call at runtime.
        if !allow_unavailable_command && let Some(reason) = command.unavailable_platform() {
            return Err(AssemblyError::CommandUnavailable(reason));
        }
        // The runtime is moved into the shared tool set; capture the probe
        // result first so the instance can report it without the tools.
        command_status = Some(command.sandbox_status());
        Some(command)
    } else {
        None
    };

    let workspace =
        Workspace::open(root).map_err(|error| AssemblyError::Workspace(Arc::new(error)))?;
    // The search runtime shares the session's workspace handle so its path
    // check uses handle-relative access; an unready sandbox or `rg` still
    // binds and rejects every call instead of failing creation.
    let search = if definition
        .tools
        .contains(&crate::definition::WorkspaceTool::SearchText)
    {
        #[cfg(test)]
        let bound = match (
            search_sandbox,
            command.as_ref().filter(|_| !command_injected),
        ) {
            (Some(sandbox), _) => crate::tools::SearchRuntime::bind_with_sandbox(
                workspace.clone(),
                root,
                external_tools,
                sandbox,
            ),
            (None, Some(cmd)) => crate::tools::SearchRuntime::bind_with_shared_sandbox(
                workspace.clone(),
                root,
                external_tools,
                cmd.shared_sandbox(),
            ),
            (None, None) => match shared_sandbox {
                Some(sandbox) => crate::tools::SearchRuntime::bind_with_shared_sandbox(
                    workspace.clone(),
                    root,
                    external_tools,
                    sandbox,
                ),
                None => crate::tools::SearchRuntime::bind(workspace.clone(), root, external_tools),
            },
        };
        #[cfg(not(test))]
        let bound = match command.as_ref() {
            Some(cmd) => crate::tools::SearchRuntime::bind_with_shared_sandbox(
                workspace.clone(),
                root,
                external_tools,
                cmd.shared_sandbox(),
            ),
            None => match shared_sandbox {
                Some(sandbox) => crate::tools::SearchRuntime::bind_with_shared_sandbox(
                    workspace.clone(),
                    root,
                    external_tools,
                    sandbox,
                ),
                None => crate::tools::SearchRuntime::bind(workspace.clone(), root, external_tools),
            },
        };
        Some(bound.map_err(|error| AssemblyError::SearchUnavailable(error.to_string()))?)
    } else {
        None
    };

    let lazy_sandbox = command
        .as_ref()
        .map(|cmd| cmd.shared_sandbox())
        .or_else(|| search.as_ref().map(|sr| sr.shared_sandbox()));
    let search_runtime = search.clone();
    let tool_limits = definition.tool_limits.clone();
    let write_limits = definition.write_limits.unwrap_or_default();
    let settings = command_settings.unwrap_or_default();
    let mut workspace_tools = match (command, search) {
        (None, None) => {
            WorkspaceTools::with_write_limits(workspace, tool_limits, write_limits, tools)
        }
        (Some(command), None) => WorkspaceTools::with_command(
            workspace,
            tool_limits,
            write_limits,
            tools,
            settings,
            Some(command),
        ),
        (command, search) => WorkspaceTools::with_runtimes(
            workspace,
            tool_limits,
            write_limits,
            tools,
            settings,
            command,
            search,
        ),
    }
    .with_storage(root, storage)
    .with_media_vault(media_vault);
    if let Some(registry) = background_shells {
        workspace_tools =
            workspace_tools.with_background_shells(registry, effective_agent_id.to_owned());
    }

    Ok(BoundWorkspaceTools {
        workspace_tools: Some(workspace_tools),
        command_status,
        lazy_sandbox,
        search_runtime,
    })
}
