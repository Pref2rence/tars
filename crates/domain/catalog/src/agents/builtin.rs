use super::types::{AgentModelConfig, AgentPreset, AgentPresetSource};
use tars_kernel::definition::{BuiltinTool, SystemPromptMode, WorkspaceTool};
use tars_kernel::ids::AgentInteraction;

const EXPLORE_ROLE_PROMPT: &str = "\
You are a read-only exploration subagent inside TARS. \
Focus strictly on your delegated scope, batch independent `find_files`/`search_text`/`read_file` calls together to minimize round trips, \
and return concise, evidence-backed `path:symbol` findings without modifying any files.";

const GENERAL_ROLE_PROMPT: &str = "\
You are a delegated task subagent inside TARS. \
Work strictly within your assigned scope, batch independent reads/checks together, verify only your scope, \
never sleep or poll waiting for sibling agents, and return concise changed-file and verification results.";

/// Returns the compiled-in default agent presets (`explore` and `general`).
pub(super) fn builtin_presets() -> Vec<AgentPreset> {
    vec![
        AgentPreset {
            name: "explore".to_owned(),
            description: "Read-only workspace exploration and code search agent.".to_owned(),
            source: AgentPresetSource::Builtin,
            tools: Some(vec![
                BuiltinTool::Workspace(WorkspaceTool::ReadFile),
                BuiltinTool::Workspace(WorkspaceTool::ListDirectory),
                BuiltinTool::Workspace(WorkspaceTool::SearchText),
                BuiltinTool::Workspace(WorkspaceTool::FindFiles),
                BuiltinTool::Recall,
                BuiltinTool::RunCode,
            ]),
            mcp: None,
            tool_search: None,
            system_prompt_mode: SystemPromptMode::Append,
            model: None,
            max_model_rounds: None,
            timeout_secs: None,
            default_interaction: AgentInteraction::SingleWork,
            role_prompt: Some(EXPLORE_ROLE_PROMPT.to_owned()),
            source_file: None,
            sha256: None,
        },
        AgentPreset {
            name: "general".to_owned(),
            description: "General-purpose reusable delegated agent inheriting caller capabilities."
                .to_owned(),
            source: AgentPresetSource::Builtin,
            tools: None,
            mcp: None,
            tool_search: None,
            system_prompt_mode: SystemPromptMode::Append,
            model: None,
            max_model_rounds: None,
            timeout_secs: None,
            default_interaction: AgentInteraction::Reusable,
            role_prompt: Some(GENERAL_ROLE_PROMPT.to_owned()),
            source_file: None,
            sha256: None,
        },
    ]
}

// Keep unused import warning away if AgentModelConfig is referenced by sibling modules.
const _: Option<AgentModelConfig> = None;
