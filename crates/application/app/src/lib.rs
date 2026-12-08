//! Internal application modules shared by the TARS executable and its consumers.
//!
//! This package is not published as a Rust SDK. Causa owns material contracts
//! and individual runs; TARS owns work admission, sessions and explicit storage.
#![deny(unsafe_code)]
#![deny(missing_docs)]

pub use application::agent;
pub use tars_catalog::agents;
pub mod application;
pub(crate) mod assembly;
pub mod collaboration;
pub use tars_catalog::commands;
pub mod compact;
pub mod config;
pub mod definition;
pub mod doctor;
pub use tars_execution::events;
pub mod export;
pub mod external_tools;
pub(crate) mod fs_atomic;
pub mod material;
mod mcp;
pub mod media;
pub mod permission;
pub use tars_context::prelude;
pub use tars_kernel::policy;
pub mod reminder;
pub use tars_sandbox as sandbox;
pub mod self_update;
pub mod session;
pub use tars_catalog::skills;
mod store;
pub use tars_kernel::time;
pub(crate) mod tools;
pub use tars_execution::usage;
pub mod workspace;

pub use application::{MAX_SESSION_TITLE_CHARS, validate_session_title};
pub use definition::{ModelSwitchOutcome, ModelSwitchTarget, SessionModelOverride};
pub use mcp::{
    McpReadyToolSummary, McpServerStatus, McpSkippedTool, McpStartError, McpTransport,
    WorkspaceMcpReport, WorkspaceMcpTrustPrompt, test_mcp_server_connection,
};
pub use tars_kernel::sources::{
    SYSTEM_REMINDER_SOURCE, is_synthetic_user_source, is_system_reminder_source,
};
pub use time::{created_at_from_id, format_timestamp_utc};
pub use workspace::WorkspaceError;
