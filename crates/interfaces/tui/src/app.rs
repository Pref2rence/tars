//! Terminal presentation state and asynchronous adapters; business rules stay in core.
mod actions;
pub(crate) mod clock;
mod commands;
mod events;
pub(crate) mod history;
mod jobs;
pub(crate) mod layout;
pub(crate) mod mcp;
mod progress;
pub(crate) mod provider;
pub(crate) mod repair;
mod rewind;
mod startup;
mod state;
mod web_search;

#[cfg(test)]
pub(crate) use crate::text::{CONFIRM_GUARD_WINDOW, CTRL_C_EXIT_GRACE_WINDOW};
#[allow(unused_imports)]
pub(crate) use clock::Clock;
#[allow(unused_imports)]
pub(crate) use commands::TRUST_PANEL_TITLE;
#[cfg(test)]
pub(crate) use commands::{COMMANDS, matching_commands};
pub(crate) use commands::{
    InfoKind, KEYBOARD_SHORTCUTS_TITLE, Panel, SlashCommandItem, SlashCommandKind,
};
pub(crate) use mcp::{McpAddField, McpDetailLineKind, McpPanelState};
pub(crate) use progress::ActiveEpisodeRendered;
pub(crate) use rewind::{RewindPanelState, RewindStep};
pub(crate) use startup::Startup;
pub(crate) use state::{
    App, AtPopupState, Confirmation, Entry, PendingClarification, PromptKind, QueuedPrompt,
    StickyPromptTarget, TextSelection, WorkspaceTrustLine, WorkspaceTrustLineKind,
};
#[allow(unused_imports)]
pub(crate) use state::{ChildAgentLiveState, FindState, HistorySearchState, UserShellCard};
pub(crate) use web_search::{
    SessionSearchSetting, WebSearchCredentialMode, WebSearchField, WebSearchPanelState,
    WebSearchStep, has_custom_backend_configured, has_official_deepseek_profile,
};

#[cfg(test)]
mod tests;

mod tool_progress;
