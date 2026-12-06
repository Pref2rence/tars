use super::state::{App, Entry, Key};
use crate::{
    text::NOTIFY_MIN_TURN_DURATION,
    transcript::{Rows, Transcript},
};
use std::sync::Arc;
use tars_app::application::{
    ApplicationError, CloseOutcome, ManagedSession, MaterialVersion, SaveStatus, SessionListing,
    WorkOutcome,
};
use tars_app::compact::{CompactionOutcome, HistoryRecord, HistoryRecordEntry};
use tars_app::session::{WorkRef, WorkResult};

/// One material read: the current Context's rows and its record index.
pub(super) struct MaterialView {
    pub(super) version: MaterialVersion,
    pub(super) transcript: Arc<Transcript>,
    pub(super) history: Vec<HistoryRecordEntry>,
    /// The Context's leading blocks that a rewrite inserted.
    pub(super) prefix: Vec<causa::kernel::ContextBlock>,
    /// IDs of blocks outside `history_range` (fixed prefix and current conversation).
    pub(super) live_tail_ids: std::collections::HashSet<causa::kernel::BlockId>,
    /// Rewrite records known in memory.
    pub(super) records: Vec<Arc<HistoryRecord>>,
}

impl MaterialView {
    /// Build the view of one snapshot off the UI thread.
    pub(super) fn read(session: &ManagedSession) -> Result<Self, String> {
        let snapshot = session
            .read_materials()
            .map_err(|error| error.to_string())?;
        let transcript = Transcript::from_materials(&snapshot.context, &snapshot.history);
        let blocks = snapshot.context.blocks();
        let prefix = blocks[transcript.history_range.clone()].to_vec();
        let live_tail_ids = blocks[..transcript.history_range.start]
            .iter()
            .chain(&blocks[transcript.history_range.end..])
            .map(causa::kernel::ContextBlock::id)
            .collect();
        let records = session.written_history_records();
        Ok(Self {
            version: snapshot.version,
            transcript: Arc::new(transcript),
            history: snapshot.history,
            prefix,
            live_tail_ids,
            records,
        })
    }
}

/// Materials and history reloaded after one explicit compaction.
pub(super) struct CompactedReload {
    pub(super) outcome: CompactionOutcome,
    pub(super) view: MaterialView,
}

pub(super) enum AgentMaterialsError {
    Busy,
    Failed(String),
}

pub(super) enum FolderTrustCheck {
    Trusted(std::path::PathBuf),
    Untrusted(Option<String>),
    InvalidWorkspace(String),
}

#[derive(Debug)]
pub(super) enum ClipboardPayload {
    Text(String),
    Image(Option<Vec<u8>>),
}

#[derive(Debug)]
pub(super) enum ClipboardReadError {
    Text(String),
    Image(String),
}

pub(super) enum Message {
    RepairInspected(
        Key,
        causa::kernel::BlockId,
        Result<
            (
                tars_app::application::RepairInspection,
                Option<String>,
                bool,
            ),
            String,
        >,
    ),
    RepairAutoChecked(
        Key,
        causa::kernel::BlockId,
        Result<super::repair::AutoRepairCheckOutcome, String>,
    ),
    RepairPlanned(
        Key,
        causa::kernel::BlockId,
        Result<tars_app::application::RepairPlan, String>,
    ),
    RepairApplied(
        Key,
        causa::kernel::BlockId,
        bool,
        Result<SaveStatus, String>,
    ),
    WorkspaceAutoRepairUpdated(Key, causa::kernel::BlockId, bool, Result<(), String>),
    Listed(u64, Result<Vec<SessionListing>, ApplicationError>),
    ListedWithPreferences(
        u64,
        Result<Vec<SessionListing>, ApplicationError>,
        std::collections::BTreeMap<String, String>,
    ),
    Opened(Key, Result<ManagedSession, ApplicationError>),
    WorkspaceRulesTrusted(Key, Result<usize, ApplicationError>),
    WorkspaceAgentsTrusted(Key, Result<usize, ApplicationError>),
    WorkspaceMcpTrusted(
        Key,
        Result<
            (
                Vec<tars_app::McpServerStatus>,
                Vec<tars_app::McpServerStatus>,
            ),
            ApplicationError,
        >,
    ),
    Finished(
        Key,
        WorkRef,
        Result<
            (
                Arc<WorkResult>,
                Arc<tars_app::session::ToolProgressSnapshot>,
            ),
            String,
        >,
    ),
    Materials(Key, Result<MaterialView, String>),
    AgentMaterials(Key, String, Result<Arc<Transcript>, AgentMaterialsError>),
    HistoryLoaded(Key, String, Result<HistoryRecord, String>),
    ToolArtifactsLoaded(
        Key,
        Option<MaterialVersion>,
        Vec<String>,
        Vec<crate::transcript::ToolDetailMeta>,
        usize,
    ),
    Compacted(Key, Result<CompactedReload, String>),
    Wrapped(Key, Rows, Option<Rows>),
    Retried(Key, Result<SaveStatus, ApplicationError>),
    Exported(Key, Result<(String, bool), String>),
    MarkdownExported {
        key: Key,
        result: Result<(std::path::PathBuf, usize), String>,
    },
    Closed(Key, Result<CloseOutcome, ApplicationError>),
    Renamed(Key, Result<Option<String>, ApplicationError>),
    Forked(
        Key,
        Result<tars_app::session::ConversationId, ApplicationError>,
        Option<Box<SessionListing>>,
    ),
    Deleted(String, Result<(), ApplicationError>),
    AgentOperationCancelled(Key, String, Result<bool, ApplicationError>),
    /// The startup sandbox check finished.
    StartupSandbox(
        super::startup::SandboxCheck,
        Option<tars_app::sandbox::SandboxStatus>,
    ),
    /// The startup tool check (or its re-resolve after an installation) finished.
    StartupTools(super::startup::ToolCheck),
    /// The consent-gated installation finished; the reason is core's own text.
    StartupInstalled(Result<(), String>),
    /// `/doctor` diagnostic lines finished loading.
    DoctorLoaded(Vec<String>),
    /// Pre-session folder-trust check finished.
    FolderTrustChecked(std::path::PathBuf, FolderTrustCheck),
    /// Silent read-only folder-trust cache refresh on session open/resume/switch finished.
    FolderTrustCheckedSilent(std::path::PathBuf, Option<std::path::PathBuf>),
    /// Persisting folder-level trust from [`FolderTrustWizard`] finished.
    FolderTrustSaved(std::path::PathBuf, Result<std::path::PathBuf, String>),
    /// `/trust` status lines finished loading.
    TrustStatusLoaded(Vec<String>),
    /// Read-only `credentials.toml` entry names refreshed for `/provider`.
    CredentialNamesLoaded(super::provider::CredentialStoreCache),
    /// Endpoint `/models` discovery finished for `/provider` Step 3.
    ProviderModelsFetched {
        generation: u64,
        result: Result<Vec<tars_app::config::DiscoveredModel>, String>,
    },
    /// Persisting provider preset & API key from `/provider` finished.
    ProviderSaved(Result<super::provider::ProviderSavedState, String>),
    /// Reading text or a raster image from the system clipboard finished.
    ClipboardReady {
        key: Option<Key>,
        result: Result<ClipboardPayload, ClipboardReadError>,
    },
    /// Cross-session persistent prompt history finished loading.
    PromptHistoryLoaded {
        seq: u64,
        workspace_root: Option<std::path::PathBuf>,
        result: Result<Vec<tars_app::application::PromptHistoryItem>, ApplicationError>,
    },
    /// Persisting a submitted prompt in SQLite prompt history finished.
    PromptHistoryRecorded,
    /// Persisting or clearing a per-model reasoning effort preference finished.
    ModelPreferenceRecorded,
    /// Explicit `!` / `!!` user shell command execution finished or handed off to background.
    UserShellFinished(
        Key,
        String,
        bool,
        Result<tars_app::application::UserShellResult, ApplicationError>,
    ),
    /// `/diff` report finished loading.
    WorkspaceDiffLoaded(
        Key,
        Result<tars_app::application::WorkspaceDiffReport, ApplicationError>,
    ),
    /// `/rewind` operation finished.
    Rewound(
        Key,
        tars_app::application::RewindMode,
        Result<super::rewind::RewindReload, ApplicationError>,
    ),
    /// `session.reconnect_mcp` finished from `/mcp`.
    McpReconnected {
        key: Key,
        server_id: String,
        result:
            Result<(tars_app::McpServerStatus, Vec<tars_app::McpServerStatus>), ApplicationError>,
    },
    /// `session.set_mcp_enabled` finished from `/mcp`.
    McpToggled {
        key: Key,
        server_id: String,
        enabled: bool,
        result:
            Result<(tars_app::McpServerStatus, Vec<tars_app::McpServerStatus>), ApplicationError>,
    },
    /// Saving an MCP server via `upsert_mcp_server` finished from `/mcp`.
    McpServerSaved {
        server_id: String,
        result: Result<Vec<tars_app::config::ConfiguredMcpServerEntry>, String>,
    },
    JobPanicked(Option<Key>, JobKind, String),
}

/// What a UI adapter job owns, so a caught panic clears only that state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JobKind {
    List,
    Open,
    TrustWorkspaceRules,
    TrustWorkspaceAgents,
    TrustWorkspaceMcp,
    Work,
    Close,
    Retry,
    Export,
    ExportMarkdown,
    Rename,
    Fork,
    Delete,
    Materials,
    AgentMaterials,
    HistoryRead,
    ToolArtifacts,
    Compact,
    Wrapping,
    CancelAgentOperation,
    Repair(causa::kernel::BlockId),
    /// One of the two startup checks.
    Startup,
    /// The consent-gated managed installation.
    StartupInstall,
    /// Read-only `/doctor` diagnostics.
    Doctor,
    /// Pre-session folder-trust lookup.
    CheckFolderTrust,
    /// Silent read-only folder-trust cache refresh on session open/resume/switch.
    CheckFolderTrustSilent,
    /// Persisting folder-level trust from the startup wizard.
    TrustWorkspaceFolder,
    /// Read-only `/trust` status lookup.
    LoadTrustStatus,
    /// Read-only `credentials.toml` name list refresh.
    LoadCredentialNames,
    /// Fetching `/models` from a provider endpoint for `/provider` Step 3.
    FetchProviderModels,
    /// Writing `credentials.toml` and `config.toml` from `/provider`.
    SaveProvider,
    /// Reading a binary image from the system clipboard.
    ReadClipboardImage,
    /// Loading cross-session persistent prompt history.
    LoadPromptHistory,
    /// Persisting a submitted prompt into SQLite prompt history.
    RecordPromptHistory,
    /// Persisting or clearing a per-model reasoning effort preference.
    ModelPreference,
    /// Executing an explicit `!` / `!!` user shell command.
    RunUserShell,
    /// Loading workspace `/diff` report.
    LoadWorkspaceDiff,
    /// Executing `/rewind` to a turn checkpoint.
    RewindSession,
    /// Reconnecting one MCP server in `/mcp`.
    ReconnectMcp,
    /// Enabling or disabling one MCP server in `/mcp`.
    ToggleMcp,
    /// Saving a new MCP server to `mcp.json` from `/mcp`.
    SaveMcpServer,
}

pub(super) fn save_label(save: &SaveStatus) -> String {
    match save {
        SaveStatus::NotTracked => "temporary".into(),
        SaveStatus::Saved { revision, .. } => format!("saved r{revision}"),
        SaveStatus::Dirty { .. } => "unsaved / running".into(),
        SaveStatus::Saving { .. } => "saving".into(),
        SaveStatus::SaveBlocked { .. } => {
            "SAVE BLOCKED - Ctrl-R retry / Ctrl-E export / Ctrl-D discard".into()
        }
    }
}
/// Longest notice shown after opening, in bytes.
const MAX_OPENED_NOTICE_BYTES: usize = 256;

/// The fixed clause shown when the session's command sandbox is unavailable.
pub(super) const COMMAND_UNAVAILABLE_NOTICE: &str = "command sandbox unavailable (see /status)";

/// The startup clause for a probed command sandbox: only an unavailable sandbox
/// adds a notice; `/status` always shows the full outcome.
pub(super) fn command_sandbox_notice(available: bool) -> Option<&'static str> {
    (!available).then_some(COMMAND_UNAVAILABLE_NOTICE)
}

/// The one-line notice after opening: a saved-mode downgrade, an unavailable
/// command sandbox and the first MCP server that did not start, with counts,
/// cut to [`MAX_OPENED_NOTICE_BYTES`]. The fixed command clause comes before the
/// free-form MCP reason so truncation cannot hide it. Status text is escaped
/// upstream.
pub(super) fn opened_notice(
    status: &[tars_app::McpServerStatus],
    downgraded: bool,
    command_notice: Option<&str>,
) -> String {
    let prefix = if downgraded {
        "Opened; permission mode reverted from full-access to ask; "
    } else {
        "Opened; "
    };
    let unavailable: Vec<_> = status.iter().filter(|server| !server.ready).collect();
    let skipped: usize = status.iter().map(|server| server.skipped_tools.len()).sum();
    let mut notice = prefix.to_owned();
    if let Some(clause) = command_notice {
        notice.push_str(clause);
        notice.push_str("; ");
    }
    if let Some(first) = unavailable.first() {
        notice.push_str(&format!(
            "MCP server '{}' is unavailable: {}",
            first.id,
            first.reason.as_deref().unwrap_or("unknown reason")
        ));
    } else {
        notice.push_str("only materials are restored, not old work records");
    }
    if unavailable.len() > 1 {
        notice.push_str(&format!(" (+{} more unavailable)", unavailable.len() - 1));
    }
    if skipped > 0 {
        notice.push_str(&format!("; {skipped} MCP tools skipped"));
    }
    if notice.len() > MAX_OPENED_NOTICE_BYTES {
        let mut end = MAX_OPENED_NOTICE_BYTES;
        while !notice.is_char_boundary(end) {
            end -= 1;
        }
        notice.truncate(end);
    }
    notice
}

/// The core-supplied notice for a non-completed work outcome, with `/compact`
/// guidance added for context-window exhaustion.
fn outcome_notice(outcome: &WorkOutcome) -> Option<String> {
    if outcome.kind == "completed" {
        return None;
    }
    if outcome.kind == "context_window_exceeded" {
        let base = outcome
            .hint
            .as_deref()
            .unwrap_or("compact the session before submitting new work");
        return Some(format!("{base}; run /compact"));
    }
    if let Some(failure) = &outcome.model_failure {
        let detail = tars_app::permission::escape_untrusted_text(&failure.detail);
        return Some(match &outcome.hint {
            Some(hint) => format!("Model error: {detail} ({hint})"),
            None => format!("Model error: {detail}"),
        });
    }
    match (&outcome.hint, &outcome.detail) {
        (Some(hint), Some(detail)) => {
            let detail = tars_app::permission::escape_untrusted_text(detail);
            Some(format!("{hint}: {detail}"))
        }
        (Some(hint), None) => Some(hint.clone()),
        (None, Some(detail)) => Some(tars_app::permission::escape_untrusted_text(detail)),
        (None, None) => None,
    }
}
pub(super) fn close_label(outcome: &CloseOutcome) -> String {
    use tars_app::application::CommitDisposition;
    let confirmation = match &outcome.pending_commit {
        None => "no pending commit".to_owned(),
        Some(CommitDisposition::Applied { .. }) => "pending commit applied".into(),
        Some(CommitDisposition::NotApplied) => "pending commit not applied".into(),
        Some(CommitDisposition::NotSubmitted) => "pending commit not submitted".into(),
        Some(CommitDisposition::Unresolved { error }) => {
            format!("pending commit UNRESOLVED: {error}")
        }
    };
    format!(
        "Closed: {}; {confirmation}; discarded unconfirmed: {}",
        save_label(&outcome.save),
        outcome.discarded_unconfirmed
    )
}

impl App {
    pub(crate) fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub(crate) async fn drive_next_job(&mut self) {
        match self.jobs.join_next().await {
            Some(Ok(message)) => self.complete(message),
            // A cancelled or ended adapter must not close other
            // sessions. Panics already arrive as JobPanicked.
            // Quitting the splash aborts its checks, so a cancelled
            // startup job is not a UI failure.
            Some(Err(error)) if error.is_cancelled() => {}
            Some(Err(error)) => {
                self.notice = format!("UI task ended: {error}");
                self.dirty = true;
            }
            None => {}
        }
    }

    pub(super) fn complete(&mut self, message: Message) {
        self.dirty = true;
        let message = match message {
            Message::ListedWithPreferences(generation, result, prefs) => {
                for (model, effort) in prefs {
                    self.model_reasoning_preferences
                        .entry(model)
                        .or_insert(effort);
                }
                Message::Listed(generation, result)
            }
            other => other,
        };
        match message {
            Message::RepairInspected(key, request, result) => {
                self.repair_inspected(key, request, result)
            }
            Message::RepairAutoChecked(key, request, result) => {
                self.repair_auto_checked(key, request, result)
            }
            Message::RepairPlanned(key, request, result) => {
                self.repair_planned(key, request, result)
            }
            Message::RepairApplied(key, request, applied, result) => {
                self.repair_applied(key, request, applied, result)
            }
            Message::WorkspaceAutoRepairUpdated(key, request, enabled, result) => {
                self.workspace_auto_repair_updated(key, request, enabled, result)
            }
            Message::Listed(generation, result) => {
                self.listing = false;
                let pending_resume = self.pending_resume_selector.take();
                let is_startup = std::mem::replace(&mut self.startup_action_pending, false);
                match result {
                    Err(error) => self.notice = error.to_string(),
                    Ok(mut listed) => {
                        listed.retain(|item| {
                            !self
                                .recently_deleted
                                .contains(item.conversation_id.as_str())
                        });
                        if generation == self.list_generation {
                            self.recently_deleted.clear();
                        }
                        for item in &listed {
                            let id = item.conversation_id.as_str().to_owned();
                            if let Some(existing) = self.entries.iter_mut().find(|e| e.id() == id) {
                                if let Ok(summary) = &item.record {
                                    let eff = summary.effective_definition();
                                    if existing.workspace_root.is_none() {
                                        existing.workspace_root = eff.workspace_root.clone();
                                    }
                                    if existing.session.is_none() {
                                        existing.model = eff.model;
                                        existing.profile = summary
                                            .model_override
                                            .as_ref()
                                            .and_then(|o| o.profile.clone());
                                        existing.prompt_cache = eff.prompt_cache;
                                        existing.code_execution = eff.code_execution;
                                        existing.title = summary.title.clone();
                                        if summary.updated_at_ms > 0 {
                                            existing.updated_at_ms = summary.updated_at_ms;
                                        }
                                    }
                                }
                                continue;
                            }
                            let (
                                model,
                                profile,
                                title,
                                updated_at_ms,
                                prompt_cache,
                                code_execution,
                                workspace_root,
                            ) = match &item.record {
                                Ok(summary) => {
                                    let eff = summary.effective_definition();
                                    (
                                        eff.model,
                                        summary
                                            .model_override
                                            .as_ref()
                                            .and_then(|o| o.profile.clone()),
                                        summary.title.clone(),
                                        summary.updated_at_ms,
                                        eff.prompt_cache,
                                        eff.code_execution,
                                        eff.workspace_root,
                                    )
                                }
                                Err(_) => {
                                    ("invalid record".into(), None, None, 0, true, None, None)
                                }
                            };
                            let mut entry = Entry::new(id, model);
                            entry.profile = profile;
                            entry.title = title;
                            if updated_at_ms > 0 {
                                entry.updated_at_ms = updated_at_ms;
                            }
                            entry.prompt_cache = prompt_cache;
                            entry.code_execution = code_execution;
                            entry.workspace_root = workspace_root;
                            entry.notice = match (&item.record, &item.active) {
                                (Err(error), _) => format!("Invalid record: {error}"),
                                (_, Err(error)) => format!("Lock status unavailable: {error}"),
                                (_, Ok(true)) => "Active in another process".into(),
                                _ => String::new(),
                            };
                            self.entries.push(entry);
                        }

                        let can_route_list = !self.quitting
                            && self.confirmation.is_none()
                            && self.folder_trust.is_none();

                        if !can_route_list {
                            // Never open sessions or install panels behind an active modal or shutdown.
                        } else if let Some(selector) = pending_resume {
                            match tars_app::application::resolve_session_selector_from_listings(
                                &selector, &listed,
                            ) {
                                Ok(id) => {
                                    if let Some(pos) =
                                        self.entries.iter().position(|e| e.id() == id.as_str())
                                    {
                                        self.switch_or_open_entry(pos);
                                    }
                                }
                                Err(err) => {
                                    self.notice =
                                        crate::transcript::display_single_line(&err.to_string());
                                    self.panel = Some(super::commands::Panel::Sessions {
                                        query: selector,
                                        selected: 0,
                                        current_workspace_only: false,
                                    });
                                }
                            }
                        } else if is_startup {
                            match self.options.startup_action.clone() {
                                crate::options::StartupAction::ContinueLatest => {
                                    match tars_app::application::resolve_session_selector_from_listings(
                                        "latest", &listed,
                                    ) {
                                        Ok(id) => {
                                            if let Some(pos) = self
                                                .entries
                                                .iter()
                                                .position(|e| e.id() == id.as_str())
                                            {
                                                self.switch_or_open_entry(pos);
                                            }
                                        }
                                        Err(
                                            tars_app::application::SessionSelectorError::NotFound {
                                                ..
                                            },
                                        ) => {
                                            self.notice =
                                                "No saved sessions to continue; use /new to start"
                                                    .into();
                                        }
                                        Err(err) => {
                                            self.notice =
                                                crate::transcript::display_single_line(
                                                    &err.to_string(),
                                                );
                                        }
                                    }
                                }
                                crate::options::StartupAction::Resume(selector) => {
                                    match tars_app::application::resolve_session_selector_from_listings(
                                        &selector, &listed,
                                    ) {
                                        Ok(id) => {
                                            if let Some(pos) = self
                                                .entries
                                                .iter()
                                                .position(|e| e.id() == id.as_str())
                                            {
                                                self.switch_or_open_entry(pos);
                                            }
                                        }
                                        Err(err) => {
                                            self.notice =
                                                crate::transcript::display_single_line(
                                                    &err.to_string(),
                                                );
                                            self.panel = Some(super::commands::Panel::Sessions {
                                                query: selector.trim().to_owned(),
                                                selected: 0,
                                                current_workspace_only: false,
                                            });
                                        }
                                    }
                                }
                                crate::options::StartupAction::OpenSessionPicker => {
                                    let selected = self
                                        .matching_sessions("")
                                        .iter()
                                        .position(|&index| index == self.selected)
                                        .unwrap_or(0);
                                    self.panel = Some(super::commands::Panel::Sessions {
                                        query: String::new(),
                                        selected,
                                        current_workspace_only: false,
                                    });
                                }
                                crate::options::StartupAction::Default => {
                                    if !self
                                        .entries
                                        .iter()
                                        .any(|e| e.session.is_some() || e.busy.is_some())
                                    {
                                        if self.options.check_folder_trust
                                            && self.panel.is_none()
                                            && self.folder_trust.is_none()
                                            && self.confirmation.is_none()
                                            && !self.quitting
                                            && let Some(workspace) = self.startup_workspace_root()
                                        {
                                            self.check_folder_trust(workspace);
                                        } else {
                                            self.finish_startup_after_trust(None);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Message::ListedWithPreferences(_, _, _) => {
                unreachable!("ListedWithPreferences unwrapped before dispatch")
            }
            Message::Opened(key, result) => {
                let now = self.clock.now();
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    match result {
                        Ok(session) => {
                            entry.turn_in_flight = false;
                            entry.turn_started_at =
                                session.status().active_work.as_ref().map(|_| now);
                            entry.approvals_rx = Some(session.connect_approvals());
                            entry.clarifications_rx = Some(session.connect_clarifications());
                            entry.session_events_rx = Some(session.subscribe_events());
                            entry.active_bg_count = session.active_background_tasks();
                            entry.viewed_agent_id = None;
                            entry.viewed_agent_label = None;
                            entry.viewed_agent_dirty = false;
                            entry.approval_queue.clear();
                            entry.approval_reason = None;
                            entry.approval_scroll = 0;
                            entry.clear_clarifications(Some("session reopened"));
                            let def = session
                                .effective_definition()
                                .unwrap_or_else(|| session.definition());
                            let prior_profile = entry.profile.take();
                            let active_profile = session.active_profile();
                            entry.model = def.model.clone();
                            entry.title = session.title();
                            entry.updated_at_ms = session.updated_at_ms();
                            entry.prompt_cache = def.prompt_cache;
                            entry.code_execution = def.code_execution;
                            entry.workspace_root = def.workspace_root.clone();
                            let report = session.open_report();
                            entry.workspace_rules_trust =
                                super::state::WorkspaceRulesTrustPrompt::from_report(
                                    &report.workspace_rules,
                                );
                            entry.workspace_agents_trust =
                                super::state::WorkspaceAgentsTrustPrompt::from_report(
                                    &report.workspace_agents,
                                );
                            entry.workspace_mcp_trust =
                                super::state::WorkspaceMcpTrustPrompt::from_open(
                                    &report.workspace_mcp,
                                    session.pending_workspace_mcp_trust().as_ref(),
                                );
                            let mcp_status = session.mcp_status();
                            entry.mcp_servers = mcp_status.clone();
                            let mcp_clean = mcp_status
                                .iter()
                                .all(|server| server.ready && server.skipped_tools.is_empty());
                            let is_new_create = entry.prepared.is_some();
                            let command_notice = session
                                .command_status()
                                .and_then(|status| command_sandbox_notice(status.is_available()));
                            entry.notice = if is_new_create
                                && !report.permission_downgraded
                                && command_notice.is_none()
                                && mcp_clean
                            {
                                "Ready · new session".into()
                            } else {
                                opened_notice(
                                    &mcp_status,
                                    report.permission_downgraded,
                                    command_notice,
                                )
                            };
                            entry.session = Some(session);
                            entry.prepared = None;
                            let opened_ws = entry.workspace_root.clone();
                            let resolved_profile = active_profile
                                .or_else(|| {
                                    prior_profile
                                        .filter(|name| self.profile_matches_definition(name, &def))
                                })
                                .or_else(|| self.unambiguous_profile_for_definition(&def));
                            if let Some(entry) = self.entry_mut(&key) {
                                entry.profile = resolved_profile;
                            }
                            self.refresh_size_flags();
                            self.refresh_custom_commands();
                            if let Some(ws) = opened_ws {
                                self.refresh_folder_trust_cache(ws);
                            }
                            self.load_prompt_history();
                            self.update_workspace_trust_guard();
                        }
                        Err(error) => {
                            entry.notice =
                                format!("Open failed: {error}; F3 retries the same operation")
                        }
                    }
                }
            }
            Message::WorkspaceRulesTrusted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("trusting workspace rules") {
                        entry.clear_busy();
                    }
                    entry.notice = match result {
                        Ok(count) => {
                            format!("Trusted workspace rules; {count} allow rule(s) active")
                        }
                        Err(error) => format!("Failed to trust workspace rules: {error}"),
                    };
                }
            }
            Message::WorkspaceAgentsTrusted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("trusting workspace agents") {
                        entry.clear_busy();
                    }
                    entry.notice = match result {
                        Ok(count) => {
                            format!("Trusted workspace agents; {count} preset(s) active")
                        }
                        Err(error) => format!("Failed to trust workspace agents: {error}"),
                    };
                }
            }
            Message::WorkspaceMcpTrusted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("trusting workspace MCP") {
                        entry.clear_busy();
                    }
                    match result {
                        Ok((merged, all_statuses)) => {
                            entry.mcp_servers = all_statuses;
                            let ready = merged.iter().filter(|s| s.ready).count();
                            let failed = merged.len().saturating_sub(ready);
                            entry.notice = if merged.is_empty() {
                                "Trusted workspace .tars/mcp.json".into()
                            } else if failed == 0 {
                                format!("Trusted workspace MCP; {ready} server(s) ready")
                            } else {
                                format!(
                                    "Trusted workspace MCP; {ready} server(s) ready, {failed} unavailable"
                                )
                            };
                        }
                        Err(error) => {
                            entry.notice = format!("Failed to trust workspace MCP: {error}");
                        }
                    }
                }
            }
            Message::Finished(key, work, result) => {
                let mut should_try_dequeue = false;
                let mut notify_body: Option<&'static str> = None;
                let now = self.clock.now();
                let view_width = self.view_width;
                let theme = self.theme();
                if let Some(entry) = self.entry_mut(&key)
                    && entry.work.as_ref() == Some(&work)
                {
                    let turn_elapsed = entry
                        .turn_started_at
                        .take()
                        .map(|started| now.saturating_duration_since(started));
                    entry.turn_in_flight = false;
                    if let Ok((_, tools)) = &result {
                        entry.tools.reconcile(tools, now);
                    }
                    // Drop any call the current transcript already shows; calls
                    // whose material has not landed yet stay visible (with rule
                    // provenance) until the next material view retires them.
                    entry
                        .tools
                        .retain_calls_not_in(&entry.transcript.committed_tool_calls);
                    entry.clear_progress();
                    entry.approval_queue.clear();
                    entry.approval_reason = None;
                    entry.approval_scroll = 0;
                    entry.clear_clarifications_for_work(&work, Some("work completed"));
                    if entry.scroll.is_some() {
                        entry.has_unread_output = true;
                    }
                    let outcome = result.as_ref().map(|(result, _)| WorkOutcome::of(result));
                    let completed = matches!(&outcome, Ok(o) if o.kind == "completed");
                    let outcome_kind = outcome.as_ref().ok().map(|o| o.kind);
                    if turn_elapsed.is_some_and(|elapsed| elapsed >= NOTIFY_MIN_TURN_DURATION) {
                        notify_body = match outcome_kind {
                            Some("completed") => Some("Turn completed"),
                            Some("cancelled") => None,
                            Some("timed_out") => Some("Turn timed out"),
                            _ => Some("Turn failed"),
                        };
                    }
                    entry.execution = outcome
                        .as_ref()
                        .map(|outcome| outcome.summary.clone())
                        .unwrap_or_else(|_| "Observation failed".to_owned());
                    let outcome_msg = outcome.as_ref().ok().and_then(outcome_notice);
                    if let Err(error) = result {
                        entry.set_turn_error(Some(error.clone()), view_width, &theme);
                        entry.notice = error;
                    } else if let Some(notice) = outcome_msg {
                        if !completed && outcome_kind != Some("cancelled") {
                            entry.set_turn_error(Some(notice.clone()), view_width, &theme);
                        } else {
                            entry.set_turn_error(None, view_width, &theme);
                        }
                        entry.notice = notice;
                    } else {
                        entry.set_turn_error(None, view_width, &theme);
                        if entry.notice.starts_with("Cancellation requested") {
                            entry.notice.clear();
                        }
                    }
                    if !entry.queued_prompts.is_empty() {
                        let status = entry.session.as_ref().map(ManagedSession::status);
                        let save_blocked = status
                            .as_ref()
                            .is_some_and(|s| matches!(s.save, SaveStatus::SaveBlocked { .. }));
                        let needs_repair = entry.session.as_ref().is_some_and(|s| {
                            s.inspect_repair(None)
                                .is_ok_and(|insp| insp.diagnosis.unpaired_count > 0)
                        });
                        if !completed || save_blocked || needs_repair {
                            entry.queue_paused = true;
                            let count = entry.queued_prompts.len();
                            let reason = match outcome_kind {
                                None => "observation failed",
                                Some(kind) if !completed => kind,
                                _ if save_blocked => "save blocked",
                                _ => "needs repair",
                            };
                            let suffix = format!(
                                "{count} queued message(s) paused — /queue pop to edit or /queue clear"
                            );
                            if entry.notice.is_empty() {
                                entry.notice = format!("Turn ended ({reason}); {suffix}");
                            } else {
                                entry.notice = format!("{}; {suffix}", entry.notice);
                            }
                        } else if !entry.queue_paused {
                            should_try_dequeue = true;
                        }
                    }
                }
                if let Some(body) = notify_body {
                    self.emit_notification("TARS", body);
                }
                if should_try_dequeue {
                    self.try_dequeue_ready();
                }
            }
            Message::Materials(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    // Discard stale root reads when the user has switched to a child agent view.
                    if entry.viewed_agent_id.is_some() {
                        entry.requested_material_version = None;
                        return;
                    }
                    entry.refreshing = false;
                    // A late material read for an instance that already closed
                    // must not rebuild a conversation view with no session.
                    if entry.session.is_none() {
                        return;
                    }
                    match result {
                        Ok(view) => {
                            if entry.superseded_material_version.as_ref() == Some(&view.version) {
                                entry.superseded_material_version = None;
                                return;
                            }
                            entry.superseded_material_version = None;
                            // A read started before `/compact` or `/rewind` would show the old
                            // materials; the compaction/rewind result reloads them.
                            if entry.busy == Some("compacting") || entry.busy == Some("rewinding") {
                                entry.requested_material_version = None;
                                return;
                            }
                            // The requested version is already on screen (installed by a
                            // reload such as compaction), so another version came from an
                            // earlier read. A newer one dropped here is read again once the
                            // save status moves past the requested version.
                            if entry.requested_material_version.is_some()
                                && entry.material_version == entry.requested_material_version
                                && Some(&view.version) != entry.requested_material_version.as_ref()
                            {
                                return;
                            }
                            // A rewrite made live supplies its rewrite records in
                            // memory, so history is expanded without file reads.
                            let rebuilt = entry.history.refresh(
                                view.history,
                                view.prefix,
                                &view.live_tail_ids,
                                &view.records,
                            );
                            if rebuilt {
                                entry.capture_scroll_anchor();
                                entry.history_anchor = None;
                            }
                            let has_new_output = entry.material_version.is_some()
                                && (entry.material_version.as_ref() != Some(&view.version)
                                    || view.transcript.text.len() > entry.transcript.text.len());
                            if entry.scroll.is_some() && has_new_output {
                                entry.has_unread_output = true;
                            }
                            entry.material_version = Some(view.version);
                            entry.material_retry_after = None;
                            entry.transcript = view.transcript;
                            entry.sync_pending_thinking_durations();
                            entry.rows = None;
                            entry
                                .tools
                                .retain_calls_not_in(&entry.transcript.committed_tool_calls);
                            if entry.notice.starts_with("Material view unavailable") {
                                entry.notice.clear();
                            }
                        }
                        Err(error) => {
                            // A failed read is retried after a delay, not once per frame.
                            entry.requested_material_version = None;
                            entry.material_retry_after = Some(
                                tokio::time::Instant::now() + std::time::Duration::from_secs(1),
                            );
                            entry.notice = format!("Material view unavailable: {error}");
                        }
                    }
                }
            }
            Message::AgentMaterials(key, agent_id, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.session.is_none()
                        || entry.viewed_agent_id.as_deref() != Some(agent_id.as_str())
                    {
                        return;
                    }
                    entry.refreshing = false;
                    if let Some(session) = &entry.session {
                        entry.viewed_agent_label =
                            session.agent_snapshot(&agent_id).map(|snap| snap.name);
                    }
                    match result {
                        Ok(transcript) => {
                            if entry.scroll.is_some()
                                && transcript.text.len() > entry.transcript.text.len()
                            {
                                entry.has_unread_output = true;
                            }
                            entry.transcript = transcript;
                            entry.sync_pending_thinking_durations();
                            entry.rows = None;
                            entry
                                .tools
                                .retain_calls_not_in(&entry.transcript.committed_tool_calls);
                            if entry.notice.starts_with("Agent materials unavailable")
                                || (entry.notice.starts_with("Child agent ")
                                    && entry
                                        .notice
                                        .contains("is running; materials will load when idle"))
                            {
                                entry.notice.clear();
                            }
                        }
                        Err(AgentMaterialsError::Busy) => {
                            let label = entry
                                .viewed_agent_label
                                .as_deref()
                                .unwrap_or(agent_id.as_str());
                            entry.notice = format!(
                                "Child agent {} is running; materials will load when idle",
                                tars_app::permission::escape_untrusted_text(label)
                            );
                        }
                        Err(AgentMaterialsError::Failed(error)) => {
                            entry.notice = format!(
                                "Agent materials unavailable: {}",
                                tars_app::permission::escape_untrusted_text(&error)
                            );
                        }
                    }
                }
            }
            Message::HistoryLoaded(key, record, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    match result {
                        Ok(document) => entry.history.insert_loaded(document),
                        Err(error) => entry.history.mark_unreadable(&record, error),
                    }
                }
            }
            Message::ToolArtifactsLoaded(key, version, lines, meta, reads) => {
                #[cfg(not(test))]
                let _ = reads;
                if let Some(entry) = self.entry_mut(&key) {
                    #[cfg(test)]
                    {
                        entry.artifact_reads = entry.artifact_reads.saturating_add(reads);
                    }
                    if entry.material_version == version
                        && self
                            .entries
                            .get(self.selected)
                            .is_some_and(|selected| selected.key == key)
                    {
                        let theme = self.theme();
                        let view_width = self.view_width;
                        if let Some(super::commands::Panel::Info {
                            title,
                            kind,
                            lines: panel_lines,
                            scroll,
                        }) = &mut self.panel
                            && title == "Recorded tool materials · viewing never executes"
                        {
                            *panel_lines = lines;
                            *kind = super::commands::InfoKind::Tools(meta);
                            let max = crate::transcript::info_panel_row_count(
                                kind,
                                panel_lines,
                                view_width,
                                &theme,
                            )
                            .saturating_sub(1);
                            *scroll = (*scroll).min(max);
                        }
                    }
                }
            }
            Message::Compacted(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    match result {
                        Ok(reload) => {
                            let outcome = reload.outcome;
                            let view = reload.view;
                            let notice = format!(
                                "Compacted ({}, {} → {} tokens); the replaced conversation remains above",
                                outcome.trigger.name(),
                                super::history::estimate_label(outcome.estimate_before),
                                super::history::estimate_label(outcome.estimate_after),
                            );
                            if entry.viewed_agent_id.is_none() {
                                let rebuilt = entry.history.refresh(
                                    view.history,
                                    view.prefix,
                                    &view.live_tail_ids,
                                    &view.records,
                                );
                                if rebuilt {
                                    entry.capture_scroll_anchor();
                                    entry.history_anchor = None;
                                }
                                entry.material_version = Some(view.version.clone());
                                entry.requested_material_version = Some(view.version);
                                entry.material_retry_after = None;
                                entry.transcript = view.transcript;
                                entry.sync_pending_thinking_durations();
                                entry.rows = None;
                            } else {
                                entry.requested_material_version = None;
                            }
                            entry.notice = notice;
                        }
                        Err(error) => entry.notice = format!("Compaction failed: {error}"),
                    }
                }
            }
            Message::Wrapped(key, rows, history_rows) => {
                let width = self.view_width;
                let theme = self.theme();
                if let Some(entry) = self.entry_mut(&key) {
                    entry.wrapping = false;
                    let accepted = Arc::ptr_eq(&rows.transcript, &entry.transcript)
                        && rows.width == width
                        && rows.theme == theme
                        && rows.thinking == entry.thinking;
                    if accepted {
                        entry.rows = Some(rows);
                    }
                    let previous = entry.history_rows.as_ref().map_or(0, Rows::len);
                    match history_rows {
                        Some(history_rows) => {
                            let current = entry.history.display();
                            if current.as_ref().is_some_and(|display| {
                                Arc::ptr_eq(&history_rows.transcript, display)
                            }) && history_rows.width == width
                                && history_rows.theme == theme
                                && history_rows.thinking == entry.thinking
                            {
                                let added = history_rows.len().saturating_sub(previous);
                                entry.history_rows = Some(history_rows);
                                if added > 0
                                    && let Some(anchor) = entry.history_anchor.take()
                                    && entry.scroll == anchor
                                    && let Some(scroll) = anchor
                                {
                                    // Keep the rows being read in place; the
                                    // regenerated header may scroll away.
                                    entry.scroll = Some(scroll.saturating_add(added));
                                }
                            }
                        }
                        None => entry.history_rows = None,
                    }
                    if accepted {
                        entry.restore_scroll_anchor();
                    }
                    if self.find.is_some()
                        && self
                            .entries
                            .get(self.selected)
                            .is_some_and(|e| e.key == key)
                    {
                        self.recompute_find_matches(false);
                    }
                }
            }
            Message::Retried(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    entry.notice = match result {
                        Ok(status) => save_label(&status),
                        Err(error) => error.to_string(),
                    };
                }
            }
            Message::Exported(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    entry.notice = match result {
                        Ok((path, importable)) => format!(
                            "Exported actual materials: {path}{}",
                            super::actions::export_warning(importable)
                        ),
                        Err(error) => format!("Export failed: {error}"),
                    };
                }
            }
            Message::MarkdownExported { key, result } => {
                if let Some(entry) = self.entry_mut(&key) {
                    if entry.busy == Some("exporting markdown") {
                        entry.clear_busy();
                    }
                    entry.notice = match result {
                        Ok((path, 0)) => format!(
                            "Exported Markdown: {}",
                            tars_app::permission::escape_untrusted_text(
                                &path.display().to_string()
                            )
                        ),
                        Ok((path, unreadable)) => format!(
                            "Exported Markdown: {} ({unreadable} unreadable history record(s))",
                            tars_app::permission::escape_untrusted_text(
                                &path.display().to_string()
                            )
                        ),
                        Err(error) => {
                            let escaped = tars_app::permission::escape_untrusted_text(&error);
                            if error
                                == "Wait for the current turn to finish before exporting Markdown"
                            {
                                escaped
                            } else {
                                format!("Markdown export failed: {escaped}")
                            }
                        }
                    };
                }
            }
            Message::StartupSandbox(check, raw) => self.startup_sandbox(check, raw),
            Message::StartupTools(check) => self.startup_tools(check),
            Message::StartupInstalled(result) => self.startup_installed(result),
            Message::DoctorLoaded(lines) => {
                if let Some(super::commands::Panel::Info {
                    title,
                    lines: panel_lines,
                    scroll,
                    ..
                }) = &mut self.panel
                    && title == super::commands::DOCTOR_PANEL_TITLE
                {
                    *panel_lines = lines;
                    *scroll = 0;
                }
            }
            Message::FolderTrustChecked(workspace, check) => {
                if self.quitting
                    || self.confirmation.is_some()
                    || self.panel.is_some()
                    || self.folder_trust.is_some()
                {
                    return;
                }
                match check {
                    FolderTrustCheck::Trusted(canonical) => {
                        self.trusted_workspace = Some(canonical);
                        self.trusted_workspace_raw = Some(workspace);
                        self.refresh_custom_commands();
                        self.finish_startup_after_trust(None);
                    }
                    FolderTrustCheck::Untrusted(read_error) => {
                        let mut wizard =
                            crate::input::FolderTrustWizard::new(workspace, self.clock.now());
                        if let Some(err) = read_error {
                            wizard.error = tars_app::permission::escape_untrusted_text(&err);
                        }
                        self.folder_trust = Some(wizard);
                        self.refresh_size_flags();
                        self.update_approval_guard();
                        self.update_workspace_trust_guard();
                    }
                    FolderTrustCheck::InvalidWorkspace(reason) => {
                        self.finish_startup_after_trust(Some(reason));
                    }
                }
            }
            Message::FolderTrustCheckedSilent(workspace, canonical) => {
                if let Some(canon) = canonical {
                    let relevant = self.active_or_cli_workspace().is_some_and(|active| {
                        super::actions::workspaces_match(&active, &canon) || active == workspace
                    });
                    if relevant || self.trusted_workspace.is_none() {
                        self.trusted_workspace = Some(canon);
                        self.trusted_workspace_raw = Some(workspace);
                        self.refresh_custom_commands();
                    }
                }
            }
            Message::FolderTrustSaved(workspace, result) => match result {
                Ok(canonical) => {
                    self.folder_trust = None;
                    self.trusted_workspace = Some(canonical);
                    self.trusted_workspace_raw = Some(workspace);
                    self.refresh_custom_commands();
                    self.refresh_size_flags();
                    self.update_approval_guard();
                    self.update_workspace_trust_guard();
                    if !self.quitting && self.confirmation.is_none() && self.panel.is_none() {
                        self.finish_startup_after_trust(None);
                    }
                }
                Err(error) => {
                    if let Some(wizard) = self.folder_trust.as_mut() {
                        wizard.saving = false;
                        wizard.error = tars_app::permission::escape_untrusted_text(&error);
                    } else {
                        self.notice = format!(
                            "Failed to trust workspace folder: {}",
                            tars_app::permission::escape_untrusted_text(&error)
                        );
                    }
                }
            },
            Message::TrustStatusLoaded(lines) => {
                if let Some(super::commands::Panel::Info {
                    title,
                    lines: panel_lines,
                    scroll,
                    ..
                }) = &mut self.panel
                    && title == super::commands::TRUST_PANEL_TITLE
                {
                    *panel_lines = lines;
                    *scroll = 0;
                }
            }
            Message::CredentialNamesLoaded(cache) => {
                self.credential_store_cache = cache;
            }
            Message::ProviderModelsFetched { generation, result } => {
                self.provider_models_fetched(generation, result);
            }
            Message::ProviderSaved(result) => {
                self.provider_saved(result);
            }
            Message::PromptHistoryLoaded {
                seq,
                workspace_root,
                result,
            } => {
                self.on_prompt_history_loaded(seq, workspace_root, result);
            }
            Message::PromptHistoryRecorded | Message::ModelPreferenceRecorded => {}
            Message::UserShellFinished(key, cmd, silent, result) => {
                let view_width = self.view_width;
                let theme = self.theme();
                let mut touched = false;
                if let Some(entry) = self.entry_mut(&key) {
                    touched = true;
                    let is_backgrounded_res = matches!(
                        &result,
                        Ok(res) if res.background_command_id.is_some()
                    );
                    if !is_backgrounded_res
                        || entry
                            .user_shell_running
                            .as_ref()
                            .is_some_and(|(running_cmd, _, _)| running_cmd == &cmd)
                    {
                        entry.user_shell_running = None;
                        entry.user_shell_cancel = None;
                    }
                    entry.active_bg_count = entry
                        .session
                        .as_ref()
                        .map_or(0, ManagedSession::active_background_tasks);
                    if entry.scroll.is_some() {
                        entry.has_unread_output = true;
                    }
                    match result {
                        Ok(shell_res) => {
                            let card = super::state::UserShellCard::from_result(
                                &shell_res, silent, view_width, &theme,
                            );
                            entry.push_user_shell_card(card, view_width, &theme);
                            if let Some(bg_id) = &shell_res.background_command_id {
                                entry.notice = format!("Moved {bg_id} to background");
                            } else {
                                if !silent {
                                    if entry.pending_shell_context.len() >= 8 {
                                        let drop_count = entry.pending_shell_context.len() + 1 - 8;
                                        entry.pending_shell_context.drain(..drop_count);
                                    }
                                    entry
                                        .pending_shell_context
                                        .push(format_pending_shell_context(&shell_res));
                                }
                                entry.notice = if shell_res.cancelled {
                                    "User shell command cancelled".into()
                                } else if shell_res.timed_out {
                                    "User shell command timed out".into()
                                } else if let Some(sig) = shell_res.signal {
                                    format!("Shell command terminated by signal {sig}")
                                } else if let Some(code) = shell_res.exit_code {
                                    if code == 0 {
                                        if silent {
                                            "Shell command exited 0 · output kept local".into()
                                        } else {
                                            "Shell command exited 0 · output included in next message"
                                                .into()
                                        }
                                    } else {
                                        format!("Shell command exited {code}")
                                    }
                                } else {
                                    "User shell command finished".into()
                                };
                            }
                        }
                        Err(err) => {
                            let raw_err = err.to_string();
                            let escaped = crate::transcript::display_single_line(&raw_err);
                            let card = super::state::UserShellCard::from_error(
                                cmd, silent, raw_err, view_width, &theme,
                            );
                            entry.push_user_shell_card(card, view_width, &theme);
                            entry.notice = format!("User shell failed: {escaped}");
                        }
                    }
                }
                if touched {
                    self.refresh_viewport_height();
                }
            }
            Message::ClipboardReady { key, result } => {
                let mut attached = false;
                match result {
                    Ok(ClipboardPayload::Text(text)) => {
                        let active_key = self.entries.get(self.selected).map(|e| &e.key);
                        if key.as_ref() == active_key {
                            if key.is_some() {
                                self.paste_into_composer(&text);
                            } else {
                                self.scratch_paste_store.paste(
                                    &mut self.scratch_editor,
                                    &text,
                                    true,
                                );
                            }
                            self.sync_at_popup();
                            self.refresh_viewport_height();
                        }
                    }
                    Ok(ClipboardPayload::Image(maybe_bytes)) => {
                        let Some(key) = key else {
                            self.notice = match maybe_bytes {
                                Some(_) => "Open a session first to attach clipboard images".into(),
                                None => "Clipboard does not contain text or an image.".into(),
                            };
                            return;
                        };
                        if let Some(entry) = self.entry_mut(&key) {
                            match maybe_bytes {
                                None => {
                                    entry.notice =
                                        "Clipboard does not contain text or an image.".into();
                                }
                                Some(bytes) => {
                                    if entry.session.is_none() {
                                        entry.notice =
                                            "Open a session first to attach clipboard images"
                                                .into();
                                        return;
                                    }
                                    if entry.viewed_agent_id.is_some() {
                                        entry.notice =
                                            "Viewing child agent (read-only); run /agents main to attach images"
                                                .into();
                                        return;
                                    }
                                    if entry.busy.is_some() {
                                        entry.notice =
                                            "Wait for the current session operation before attaching images"
                                                .into();
                                        return;
                                    }
                                    let max = tars_app::media::MAX_IMAGES_PER_MESSAGE;
                                    if entry.pending_images.len() >= max {
                                        entry.notice = format!(
                                            "Cannot attach image: max {max} images per message ({} pending)",
                                            entry.pending_images.len()
                                        );
                                        return;
                                    }
                                    let seq = entry.next_clipboard_image_seq;
                                    let name = format!("clipboard-{seq}.png");
                                    match tars_app::media::prepare_image_from_bytes(
                                        bytes,
                                        Some(&name),
                                    ) {
                                        Ok(prepared) => {
                                            entry.next_clipboard_image_seq = seq.saturating_add(1);
                                            let size = crate::input::image::format_human_size(
                                                prepared.size_bytes,
                                            );
                                            let media_type = prepared.media_type;
                                            entry.pending_images.push(prepared);
                                            entry.notice = format!(
                                                "Attached {name} ({media_type}, {size}) — {} pending",
                                                entry.pending_images.len()
                                            );
                                            attached = true;
                                        }
                                        Err(err) => {
                                            let sanitized = crate::transcript::display_single_line(
                                                &err.to_string(),
                                            );
                                            entry.notice =
                                                format!("Clipboard image rejected: {sanitized}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(err) => {
                        let msg = match err {
                            ClipboardReadError::Text(detail) => {
                                let sanitized = crate::transcript::display_single_line(&detail);
                                format!("Clipboard text failed: {sanitized}")
                            }
                            ClipboardReadError::Image(detail) => {
                                let sanitized = crate::transcript::display_single_line(&detail);
                                format!("Clipboard image failed: {sanitized}")
                            }
                        };
                        if let Some(key) = key
                            && let Some(entry) = self.entry_mut(&key)
                        {
                            entry.notice = msg;
                        } else {
                            self.notice = msg;
                        }
                    }
                }
                if attached {
                    self.refresh_viewport_height();
                }
            }
            Message::AgentOperationCancelled(key, agent_name, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    let escaped = tars_app::permission::escape_untrusted_text(&agent_name);
                    entry.notice = match result {
                        Ok(true) => format!("Cancelled running operation for agent {escaped}"),
                        Ok(false) => format!("Agent {escaped} has no running operation"),
                        Err(error) => format!("Failed to cancel agent {escaped}: {error}"),
                    };
                }
            }
            Message::Renamed(key, result) => {
                if let Some(entry) = self.entry_mut(&key) {
                    match result {
                        Ok(updated) => {
                            entry.title = updated.clone();
                            if let Some(session) = &entry.session {
                                entry.updated_at_ms = session.updated_at_ms();
                            }
                            entry.notice = match updated {
                                Some(title) => format!(
                                    "Renamed session to \"{}\"",
                                    tars_app::permission::escape_untrusted_text(&title)
                                ),
                                None => "Cleared session title".into(),
                            };
                        }
                        Err(error) => {
                            entry.notice = format!("Rename failed: {error}");
                        }
                    }
                }
            }
            Message::Forked(key, result, listing) => {
                let fallback = self.entry_mut(&key).map(|entry| {
                    if entry.busy == Some("forking") {
                        entry.clear_busy();
                    }
                    (
                        entry.model.clone(),
                        entry.profile.clone(),
                        entry.prompt_cache,
                        entry.code_execution,
                        entry.workspace_root.clone(),
                    )
                });
                match result {
                    Ok(new_id) => {
                        let new_id_str = new_id.as_str().to_owned();
                        let short = new_id_str.get(..8).unwrap_or(&new_id_str).to_owned();
                        if self.entries.iter().all(|e| e.id() != new_id_str) {
                            let (
                                model,
                                profile,
                                title,
                                updated_at_ms,
                                prompt_cache,
                                code_execution,
                                workspace_root,
                            ) = match listing.and_then(|item| item.record.ok()) {
                                Some(summary) => {
                                    let eff = summary.effective_definition();
                                    (
                                        eff.model,
                                        summary
                                            .model_override
                                            .as_ref()
                                            .and_then(|o| o.profile.clone()),
                                        summary.title,
                                        summary.updated_at_ms,
                                        eff.prompt_cache,
                                        eff.code_execution,
                                        eff.workspace_root,
                                    )
                                }
                                None => {
                                    let (m, p, pc, ce, ws) = fallback.unwrap_or_else(|| {
                                        ("unknown".into(), None, true, None, None)
                                    });
                                    (m, p, None, 0, pc, ce, ws)
                                }
                            };
                            let mut entry = Entry::new(new_id_str.clone(), model);
                            entry.profile = profile;
                            entry.title = title;
                            if updated_at_ms > 0 {
                                entry.updated_at_ms = updated_at_ms;
                            }
                            entry.prompt_cache = prompt_cache;
                            entry.code_execution = code_execution;
                            entry.workspace_root = workspace_root;
                            self.entries.push(entry);
                        }
                        if let Some(pos) = self.entries.iter().position(|e| e.id() == new_id_str) {
                            self.selected = pos;
                            self.clear_session_overlays();
                            self.refresh_size_flags();
                            self.open();
                            self.update_approval_guard();
                            self.update_workspace_trust_guard();
                        }
                        self.notice = format!("Forked session {short}");
                    }
                    Err(error) => {
                        if let Some(entry) = self.entry_mut(&key) {
                            entry.notice = format!("Fork failed: {error}");
                        } else {
                            self.notice = format!("Fork failed: {error}");
                        }
                    }
                }
            }
            Message::Deleted(id, result) => {
                if let Some(entry) = self.entries.iter_mut().find(|e| e.id() == id)
                    && entry.busy == Some("deleting")
                {
                    entry.clear_busy();
                }
                let short = id.get(..8).unwrap_or(&id).to_owned();
                match result {
                    Ok(()) => {
                        self.list_generation = self.list_generation.saturating_add(1);
                        self.recently_deleted.insert(id.clone());
                        if let Some(pos) = self.entries.iter().position(|e| e.id() == id) {
                            let deleted_selected = pos == self.selected;
                            self.entries.remove(pos);
                            if self.entries.is_empty() {
                                self.selected = 0;
                            } else if pos < self.selected {
                                self.selected -= 1;
                            } else if self.selected >= self.entries.len() {
                                self.selected = self.entries.len() - 1;
                            }
                            if deleted_selected || self.entries.is_empty() {
                                self.clear_session_overlays();
                            }
                            self.refresh_size_flags();
                            self.update_approval_guard();
                            self.update_workspace_trust_guard();
                        }
                        self.notice = format!("Deleted session {short}");
                    }
                    Err(error) => {
                        self.recently_deleted.remove(&id);
                        self.notice = format!("Delete failed: {error}");
                    }
                }
            }
            Message::Closed(key, result) => {
                let theme = self.theme();
                if let Some(entry) = self.entry_mut(&key) {
                    entry.clear_busy();
                    entry.approvals_rx = None;
                    entry.approval_queue.clear();
                    entry.approval_reason = None;
                    entry.approval_scroll = 0;
                    entry.clarifications_rx = None;
                    entry.clear_clarifications(Some("session closed"));
                    match &result {
                        Ok(outcome) => {
                            let was_viewing_child = entry.viewed_agent_id.take().is_some();
                            if let Some(tok) = entry.user_shell_cancel.take() {
                                tok.cancel();
                            }
                            entry.user_shell_running = None;
                            entry.user_shell_cards.clear();
                            entry.rebuild_user_shell_lines(0, &theme);
                            entry.pending_shell_context.clear();
                            entry.session = None;
                            entry.session_events_rx = None;
                            entry.active_bg_count = 0;
                            entry.child_progress.clear();
                            entry.known_agent_names.clear();
                            entry.viewed_agent_label = None;
                            entry.viewed_agent_dirty = false;
                            if was_viewing_child {
                                entry.transcript = Arc::new(Transcript::default());
                                entry.rows = None;
                                entry.scroll = None;
                                entry.has_unread_output = false;
                            }
                            entry.workspace_rules_trust = None;
                            entry.workspace_agents_trust = None;
                            entry.workspace_mcp_trust = None;
                            entry.mcp_servers.clear();
                            entry.prepared = None;
                            entry.work = None;
                            entry.turn_in_flight = false;
                            entry.turn_started_at = None;
                            entry.queued_prompts.clear();
                            entry.queue_paused = false;
                            entry.pending_images.clear();
                            entry.next_clipboard_image_seq = 1;
                            entry.execution = "No work in this instance".into();
                            entry.clear_progress();
                            entry.set_turn_error(None, 0, &theme);
                            entry.clear_history();
                            entry.tools = super::tool_progress::ToolView::default();
                            entry.editor = crate::input::editor();
                            entry.paste_store.clear();
                            entry.reset_history_cursor();
                            entry.status = "Closed; F3 to reopen".into();
                            entry.notice = close_label(outcome);
                        }
                        Err(error) => {
                            entry.notice = format!(
                                "Close failed: {error}; owner retained. Retry, export or explicitly discard."
                            )
                        }
                    }
                }
                match result {
                    Ok(outcome) => {
                        if self.notice.starts_with("Exit paused")
                            && !self
                                .entries
                                .iter()
                                .any(|entry| entry.notice.starts_with("Close failed"))
                        {
                            self.notice.clear();
                        }
                        self.exit_reports
                            .push(format!("{}: {}", key.id, close_label(&outcome)))
                    }
                    Err(_) => {
                        self.quitting = false;
                        self.notice = "Exit paused: a session could not be saved. Resolve it before quitting.".into();
                    }
                }
            }
            Message::WorkspaceDiffLoaded(key, result) => {
                self.workspace_diff_loaded(key, result);
            }
            Message::Rewound(key, mode, result) => {
                self.rewound(key, mode, result);
            }
            Message::McpReconnected {
                key,
                server_id,
                result,
            } => {
                let (notice_text, next_statuses, err_text) = match result {
                    Ok((status, all_statuses)) => {
                        let escaped = tars_app::permission::escape_untrusted_text(&server_id);
                        let msg = if status.ready {
                            format!(
                                "Reconnected MCP server '{escaped}' ({} tool(s))",
                                status.ready_tools.len()
                            )
                        } else {
                            let reason = status.reason.as_deref().unwrap_or("unknown reason");
                            format!(
                                "MCP server '{escaped}' failed: {}",
                                tars_app::permission::escape_untrusted_text(reason)
                            )
                        };
                        (Some(msg), Some(all_statuses), None)
                    }
                    Err(err) => {
                        let msg = format!(
                            "Failed to reconnect MCP server '{}': {err}",
                            tars_app::permission::escape_untrusted_text(&server_id)
                        );
                        (Some(msg.clone()), None, Some(msg))
                    }
                };
                if let Some(entry) = self.entry_mut(&key) {
                    if let Some(statuses) = &next_statuses {
                        entry.mcp_servers = statuses.clone();
                    }
                    if let Some(msg) = &notice_text {
                        entry.notice = msg.clone();
                    }
                }
                if let Some(super::commands::Panel::Mcp(panel)) = &mut self.panel
                    && panel.session_key.as_ref() == Some(&key)
                {
                    panel.busy = None;
                    if let Some(statuses) = next_statuses {
                        panel.session_statuses = statuses;
                        panel.clamp_selection();
                    }
                    if let Some(err) = err_text {
                        panel.error = Some(err);
                    } else {
                        panel.error = None;
                        panel.notice = notice_text;
                    }
                }
            }
            Message::McpToggled {
                key,
                server_id,
                enabled,
                result,
            } => {
                let (notice_text, next_statuses, err_text) = match result {
                    Ok((status, all_statuses)) => {
                        let escaped = tars_app::permission::escape_untrusted_text(&server_id);
                        let msg = if !enabled {
                            format!("Disabled MCP server '{escaped}' in session")
                        } else if status.ready {
                            format!(
                                "Enabled MCP server '{escaped}' ({} tool(s))",
                                status.ready_tools.len()
                            )
                        } else {
                            let reason = status.reason.as_deref().unwrap_or("unknown reason");
                            format!(
                                "Enabled MCP server '{escaped}', but connection failed: {}",
                                tars_app::permission::escape_untrusted_text(reason)
                            )
                        };
                        (Some(msg), Some(all_statuses), None)
                    }
                    Err(err) => {
                        let msg = format!(
                            "Failed to update MCP server '{}': {err}",
                            tars_app::permission::escape_untrusted_text(&server_id)
                        );
                        (Some(msg.clone()), None, Some(msg))
                    }
                };
                if let Some(entry) = self.entry_mut(&key) {
                    if let Some(statuses) = &next_statuses {
                        entry.mcp_servers = statuses.clone();
                    }
                    if let Some(msg) = &notice_text {
                        entry.notice = msg.clone();
                    }
                }
                if let Some(super::commands::Panel::Mcp(panel)) = &mut self.panel
                    && panel.session_key.as_ref() == Some(&key)
                {
                    panel.busy = None;
                    if let Some(statuses) = next_statuses {
                        panel.session_statuses = statuses;
                        panel.clamp_selection();
                    }
                    if let Some(err) = err_text {
                        panel.error = Some(err);
                    } else {
                        panel.error = None;
                        panel.notice = notice_text;
                    }
                }
            }
            Message::McpServerSaved { server_id, result } => match result {
                Ok(entries) => {
                    let escaped = tars_app::permission::escape_untrusted_text(&server_id);
                    let notice = format!(
                        "Saved MCP server '{escaped}' to mcp.json (applies to new sessions; saved sessions unchanged)"
                    );
                    if let Some(entry) = self.entries.get_mut(self.selected) {
                        entry.notice = notice.clone();
                    } else {
                        self.notice = notice.clone();
                    }
                    if let Some(super::commands::Panel::Mcp(panel)) = &mut self.panel {
                        panel.configured_entries = entries;
                        panel.config_path_error = None;
                        panel.add_form = None;
                        panel.error = None;
                        panel.notice = Some(notice);
                        if let Some(pos) = panel.rows().iter().position(|row| row.id == server_id) {
                            panel.selected = pos;
                        } else {
                            panel.clamp_selection();
                        }
                    }
                }
                Err(err) => {
                    if let Some(super::commands::Panel::Mcp(panel)) = &mut self.panel
                        && let Some(form) = &mut panel.add_form
                    {
                        form.saving = false;
                        form.error = Some(err);
                    } else {
                        self.notice = format!("Failed to save MCP server: {err}");
                    }
                }
            },
            Message::JobPanicked(key, kind, detail) => {
                let detail = tars_app::permission::escape_untrusted_text(&detail);
                let message = format!("Background task failed: {detail}");
                if kind == JobKind::List {
                    self.listing = false;
                    self.pending_resume_selector = None;
                    self.startup_action_pending = false;
                    self.notice = message;
                    return;
                }
                if matches!(kind, JobKind::Startup | JobKind::StartupInstall) {
                    self.startup_failed(&detail);
                    return;
                }
                if kind == JobKind::Doctor {
                    if let Some(super::commands::Panel::Info {
                        title,
                        lines: panel_lines,
                        scroll,
                        ..
                    }) = &mut self.panel
                        && title == super::commands::DOCTOR_PANEL_TITLE
                    {
                        *panel_lines = vec![message.clone()];
                        *scroll = 0;
                    }
                    self.notice = message;
                    return;
                }
                if kind == JobKind::LoadTrustStatus {
                    if let Some(super::commands::Panel::Info {
                        title,
                        lines: panel_lines,
                        scroll,
                        ..
                    }) = &mut self.panel
                        && title == super::commands::TRUST_PANEL_TITLE
                    {
                        *panel_lines = vec![message.clone()];
                        *scroll = 0;
                    }
                    self.notice = message;
                    return;
                }
                if kind == JobKind::CheckFolderTrust || kind == JobKind::CheckFolderTrustSilent {
                    if kind == JobKind::CheckFolderTrust {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::TrustWorkspaceFolder {
                    if let Some(wizard) = self.folder_trust.as_mut() {
                        wizard.saving = false;
                        wizard.error = message.clone();
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::LoadCredentialNames {
                    self.credential_store_cache = super::provider::CredentialStoreCache::Error;
                    return;
                }
                if matches!(
                    kind,
                    JobKind::LoadPromptHistory | JobKind::RecordPromptHistory
                ) {
                    return;
                }
                if kind == JobKind::FetchProviderModels {
                    if let Some(super::commands::Panel::Provider(wizard)) = self.panel.as_mut()
                        && wizard.step == super::provider::ProviderWizardStep::SelectModels
                    {
                        wizard.model_fetch_status =
                            super::provider::ModelFetchStatus::Failed(message);
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::SaveProvider {
                    if let Some(super::commands::Panel::Provider(wizard)) = self.panel.as_mut() {
                        wizard.saving = false;
                        wizard.error = message.clone();
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                if kind == JobKind::SaveMcpServer {
                    if let Some(super::commands::Panel::Mcp(panel)) = self.panel.as_mut()
                        && let Some(form) = &mut panel.add_form
                    {
                        form.saving = false;
                        form.error = Some(message);
                    } else {
                        self.notice = message;
                    }
                    return;
                }
                let Some(key) = key else {
                    self.notice = message;
                    return;
                };
                if kind == JobKind::Delete {
                    self.recently_deleted.remove(&key.id);
                }
                let mut panicked_repair = None;
                let mut panicked_close = false;
                if let Some(entry) = self.entry_mut(&key) {
                    let clear_busy = |entry: &mut Entry, label: &str| {
                        if entry.busy == Some(label) {
                            entry.clear_busy();
                        }
                    };
                    match kind {
                        JobKind::List => unreachable!("handled before the entry lookup"),
                        JobKind::Startup
                        | JobKind::StartupInstall
                        | JobKind::Doctor
                        | JobKind::CheckFolderTrust
                        | JobKind::CheckFolderTrustSilent
                        | JobKind::TrustWorkspaceFolder
                        | JobKind::LoadTrustStatus
                        | JobKind::LoadCredentialNames
                        | JobKind::FetchProviderModels
                        | JobKind::SaveProvider
                        | JobKind::SaveMcpServer
                        | JobKind::LoadPromptHistory
                        | JobKind::RecordPromptHistory
                        | JobKind::ModelPreference => {
                            unreachable!("handled before the entry lookup")
                        }
                        JobKind::Materials | JobKind::AgentMaterials => {
                            entry.refreshing = false;
                            entry.requested_material_version = None;
                            entry.material_retry_after = Some(
                                tokio::time::Instant::now() + std::time::Duration::from_secs(1),
                            );
                            entry.notice = message.clone();
                        }
                        JobKind::HistoryRead => {
                            entry.history.cancel_read();
                            entry.notice = message.clone();
                        }
                        JobKind::ToolArtifacts
                        | JobKind::CancelAgentOperation
                        | JobKind::ReadClipboardImage => {
                            entry.notice = message.clone();
                        }
                        JobKind::Compact => {
                            clear_busy(entry, "compacting");
                            entry.requested_material_version = None;
                            entry.notice = message.clone();
                        }
                        JobKind::Wrapping => {
                            entry.wrapping = false;
                            entry.notice = message.clone();
                        }
                        JobKind::Repair(request) => {
                            clear_busy(entry, "repairing materials");
                            if entry.repair_job == Some(request) {
                                entry.repair_job = None;
                            }
                            if entry
                                .pending_repair_submit
                                .as_ref()
                                .is_some_and(|(id, _)| *id == request)
                            {
                                entry.pending_repair_submit = None;
                            }
                            panicked_repair = Some(request);
                            entry.notice = message.clone();
                        }
                        JobKind::Open => {
                            clear_busy(entry, "opening");
                            entry.notice = message.clone();
                        }
                        JobKind::TrustWorkspaceRules => {
                            clear_busy(entry, "trusting workspace rules");
                            entry.notice = message.clone();
                        }
                        JobKind::TrustWorkspaceAgents => {
                            clear_busy(entry, "trusting workspace agents");
                            entry.notice = message.clone();
                        }
                        JobKind::TrustWorkspaceMcp => {
                            clear_busy(entry, "trusting workspace MCP");
                            entry.notice = message.clone();
                        }
                        JobKind::Close => {
                            clear_busy(entry, "closing");
                            panicked_close = true;
                            entry.notice = message.clone();
                        }
                        JobKind::Retry => {
                            clear_busy(entry, "retrying save");
                            entry.notice = message.clone();
                        }
                        JobKind::Export => {
                            clear_busy(entry, "exporting");
                            entry.notice = message.clone();
                        }
                        JobKind::ExportMarkdown => {
                            clear_busy(entry, "exporting markdown");
                            entry.notice = message.clone();
                        }
                        JobKind::Rename => {
                            entry.notice = message.clone();
                        }
                        JobKind::Fork => {
                            clear_busy(entry, "forking");
                            entry.notice = message.clone();
                        }
                        JobKind::Delete => {
                            clear_busy(entry, "deleting");
                            entry.notice = message.clone();
                        }
                        JobKind::Work => {
                            // The core work may still run; only the local
                            // observation adapter is gone.
                            entry.turn_in_flight = false;
                            if !entry.is_turn_running() {
                                entry.turn_started_at = None;
                            }
                            if !entry.queued_prompts.is_empty() {
                                entry.queue_paused = true;
                            }
                            entry.notice = message.clone();
                        }
                        JobKind::RunUserShell => {
                            entry.user_shell_running = None;
                            entry.user_shell_cancel = None;
                            entry.notice = message.clone();
                        }
                        JobKind::LoadWorkspaceDiff => {
                            if entry.notice == "Loading workspace diff..." {
                                entry.notice.clear();
                            }
                            entry.notice = message.clone();
                        }
                        JobKind::RewindSession => {
                            clear_busy(entry, "rewinding");
                            entry.requested_material_version = None;
                            entry.notice = message.clone();
                        }
                        JobKind::ReconnectMcp | JobKind::ToggleMcp => {
                            entry.notice = message.clone();
                            if let Some(super::commands::Panel::Mcp(panel)) = &mut self.panel
                                && panel.session_key.as_ref() == Some(&key)
                            {
                                panel.busy = None;
                                panel.error = Some(message.clone());
                            }
                        }
                    }
                }
                self.refresh_viewport_height();
                if panicked_close && self.quitting {
                    self.quitting = false;
                    self.notice =
                        "Exit paused: a session close failed. Resolve it before quitting.".into();
                }
                if let Some(request) = panicked_repair
                    && let Some(super::Panel::Repair(panel)) = &mut self.panel
                    && panel.key == key
                    && panel.request == request
                {
                    panel.busy = false;
                    panel.lines = vec![message];
                } else if kind == JobKind::RewindSession
                    && let Some(super::Panel::Rewind(panel)) = &mut self.panel
                    && panel.key == key
                {
                    panel.busy = false;
                    panel.error = Some(message);
                }
            }
        }
    }

    /// Switch to an existing open entry or open a closed entry at `pos`.
    pub(super) fn switch_or_open_entry(&mut self, pos: usize) {
        if pos >= self.entries.len() {
            return;
        }
        if pos != self.selected {
            self.cancel_selected_user_shell();
        }
        let entry = &self.entries[pos];
        let already_open = entry.session.is_some();
        let busy = entry.busy.is_some();
        self.panel = None;
        self.selected = pos;
        self.clear_session_overlays();
        self.refresh_size_flags();
        self.update_approval_guard();
        self.update_workspace_trust_guard();
        if already_open {
            self.refresh_custom_commands();
            if let Some(ws) = self
                .entries
                .get(pos)
                .and_then(|entry| entry.workspace_root.clone())
            {
                self.refresh_folder_trust_cache(ws);
            }
            self.seed_entry_from_history_cache(pos);
            self.load_prompt_history();
            self.notice.clear();
        } else if !busy {
            self.seed_entry_from_history_cache(pos);
            self.open();
        }
    }

    /// Run one UI adapter job and turn a panic into a session-scoped message.
    /// The event loop keeps running so unrelated sessions stay usable.
    pub(super) fn spawn_job<F>(&mut self, key: Option<Key>, kind: JobKind, job: F)
    where
        F: std::future::Future<Output = Message> + Send + 'static,
    {
        spawn_job(&mut self.jobs, key, kind, job);
    }
}

/// Run blocking UI work with the same panic-hook suppression as a job poll.
pub(super) async fn blocking<F, T>(work: F) -> Result<T, tokio::task::JoinError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let _guard = crate::terminal::SuppressTerminalRestore::enter();
        work()
    })
    .await
}

/// Field-taking form for call sites already borrowing `entries`.
pub(super) fn spawn_job<F>(
    jobs: &mut tokio::task::JoinSet<Message>,
    key: Option<Key>,
    kind: JobKind,
    job: F,
) where
    F: std::future::Future<Output = Message> + Send + 'static,
{
    jobs.spawn(async move {
        use futures_util::FutureExt;
        let job = SuppressRestore {
            inner: Box::pin(job),
        };
        match std::panic::AssertUnwindSafe(job).catch_unwind().await {
            Ok(message) => message,
            Err(payload) => Message::JobPanicked(key, kind, panic_detail(payload)),
        }
    });
}

/// Keep the terminal panic hook from restoring raw mode when the panic is
/// caught by the job wrapper. The flag is set around each poll because a
/// future may move between runtime worker threads.
struct SuppressRestore<F> {
    inner: std::pin::Pin<Box<F>>,
}

impl<F: std::future::Future> std::future::Future for SuppressRestore<F> {
    type Output = F::Output;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let _guard = crate::terminal::SuppressTerminalRestore::enter();
        self.inner.as_mut().poll(context)
    }
}

fn format_pending_shell_context(res: &tars_app::application::UserShellResult) -> String {
    let status = if res.cancelled {
        "cancelled".to_owned()
    } else if res.timed_out {
        "timed out".to_owned()
    } else if let Some(sig) = res.signal {
        format!("signal {sig}")
    } else if let Some(code) = res.exit_code {
        format!("exit {code}")
    } else {
        "finished".to_owned()
    };
    let cmd = crate::transcript::display_single_line(&res.command);
    let output_trimmed = res.output.trim();
    if output_trimmed.is_empty() {
        format!(
            "[User ran shell command `{cmd}` ({status}, {}ms)]",
            res.wall_time_ms
        )
    } else {
        const MAX_CONTEXT_CHARS: usize = 1500;
        let snippet: String = output_trimmed.chars().take(MAX_CONTEXT_CHARS).collect();
        let truncated_here = output_trimmed.chars().nth(MAX_CONTEXT_CHARS).is_some();
        let suffix = if truncated_here || res.truncated {
            "\n… (truncated)"
        } else {
            ""
        };
        format!(
            "[User ran shell command `{cmd}` ({status}, {}ms)]\n```text\n{snippet}{suffix}\n```",
            res.wall_time_ms
        )
    }
}

fn panic_detail(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "UI adapter task panicked".into()
    }
}
