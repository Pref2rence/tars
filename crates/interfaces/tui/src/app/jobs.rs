use super::state::{App, Key};
use crate::transcript::{Rows, Transcript};
use std::sync::Arc;
use tars_app::application::{
    ApplicationError, CloseOutcome, ManagedSession, MaterialVersion, SaveStatus, SessionListing,
    WorkOutcome,
};
use tars_context::compact::{CompactionOutcome, HistoryRecord, HistoryRecordEntry};
use tars_execution::session::{WorkRef, WorkResult};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClipboardPasteTarget {
    Composer,
    CommandsPanel,
    SessionsPanel,
    SkillsPanel,
    ModelsPanel,
    ProviderPanel,
    McpPanel,
    WebSearchPanel,
    ApprovalReason,
    ClarificationCustom,
    FindBar,
    HistorySearch,
}

#[derive(Debug)]
pub(super) enum ClipboardPayload {
    Text(super::provider::SecretBox),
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
    WorkspaceConfigTrusted(Key, Result<bool, ApplicationError>),
    WorkspaceMcpTrusted(
        Key,
        Result<
            (
                Vec<tars_extensions::mcp::McpServerStatus>,
                Vec<tars_extensions::mcp::McpServerStatus>,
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
                Arc<tars_execution::session::ToolProgressSnapshot>,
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
        Result<tars_execution::session::ConversationId, ApplicationError>,
        Option<Box<SessionListing>>,
    ),
    Deleted(String, Result<(), ApplicationError>),
    AgentOperationCancelled(Key, String, Result<bool, ApplicationError>),
    /// The startup sandbox check finished.
    StartupSandbox(
        super::startup::SandboxCheck,
        Option<tars_sandbox::SandboxStatus>,
        Option<tars_sandbox::LazySandbox>,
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
        result: Result<Vec<tars_config::DiscoveredModel>, String>,
    },
    /// Persisting provider preset & API key from `/provider` finished.
    ProviderSaved(Result<super::provider::ProviderSavedState, String>),
    /// Persisting `[web_search]` backend & API key from `/web_search` finished.
    WebSearchSaved(Result<super::web_search::WebSearchSavedState, String>),
    /// Reading text or a raster image from the system clipboard finished.
    ClipboardReady {
        key: Option<Key>,
        target: ClipboardPasteTarget,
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
    RewindPointsLoaded(
        Key,
        causa::kernel::BlockId,
        Result<(Vec<tars_app::application::RewindPoint>, bool), ApplicationError>,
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
        result: Result<
            (
                tars_extensions::mcp::McpServerStatus,
                Vec<tars_extensions::mcp::McpServerStatus>,
            ),
            ApplicationError,
        >,
    },
    /// `session.set_mcp_enabled` finished from `/mcp`.
    McpToggled {
        key: Key,
        server_id: String,
        enabled: bool,
        result: Result<
            (
                tars_extensions::mcp::McpServerStatus,
                Vec<tars_extensions::mcp::McpServerStatus>,
            ),
            ApplicationError,
        >,
    },
    /// Saving an MCP server via `upsert_mcp_server` finished from `/mcp`.
    McpServerSaved {
        server_id: String,
        result: Result<Vec<tars_config::ConfiguredMcpServerEntry>, String>,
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
    TrustWorkspaceConfig,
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
    /// Writing `credentials.toml` and `[web_search]` in `config.toml` from `/web_search`.
    SaveWebSearch,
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
    LoadRewindPoints(causa::kernel::BlockId),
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
    status: &[tars_extensions::mcp::McpServerStatus],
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
pub(super) fn outcome_notice(outcome: &WorkOutcome) -> Option<String> {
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
        let detail = tars_governance::escape_untrusted_text(&failure.detail);
        return Some(match &outcome.hint {
            Some(hint) => format!("Model error: {detail} ({hint})"),
            None => format!("Model error: {detail}"),
        });
    }
    match (&outcome.hint, &outcome.detail) {
        (Some(hint), Some(detail)) => {
            let detail = tars_governance::escape_untrusted_text(detail);
            Some(format!("{hint}: {detail}"))
        }
        (Some(hint), None) => Some(hint.clone()),
        (None, Some(detail)) => Some(tars_governance::escape_untrusted_text(detail)),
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
            m @ (Message::Listed(_, _)
            | Message::Opened(_, _)
            | Message::WorkspaceRulesTrusted(_, _)
            | Message::WorkspaceAgentsTrusted(_, _)
            | Message::WorkspaceConfigTrusted(_, _)
            | Message::WorkspaceMcpTrusted(_, _)) => self.complete_lifecycle(m),
            m @ (Message::Finished(_, _, _)
            | Message::Materials(_, _)
            | Message::AgentMaterials(_, _, _)
            | Message::HistoryLoaded(_, _, _)
            | Message::ToolArtifactsLoaded(_, _, _, _, _)
            | Message::Compacted(_, _)
            | Message::Wrapped(_, _, _)
            | Message::Retried(_, _)
            | Message::Exported(_, _)
            | Message::MarkdownExported { .. }) => self.complete_work(m),
            Message::StartupSandbox(check, raw, lazy) => self.startup_sandbox(check, raw, lazy),
            Message::StartupTools(check) => self.startup_tools(check),
            Message::StartupInstalled(result) => self.startup_installed(result),
            m @ (Message::DoctorLoaded(_)
            | Message::FolderTrustChecked(_, _)
            | Message::FolderTrustCheckedSilent(_, _)
            | Message::FolderTrustSaved(_, _)
            | Message::TrustStatusLoaded(_)
            | Message::CredentialNamesLoaded(_)
            | Message::ProviderModelsFetched { .. }
            | Message::ProviderSaved(_)
            | Message::WebSearchSaved(_)
            | Message::PromptHistoryLoaded { .. }
            | Message::UserShellFinished(_, _, _, _)
            | Message::ClipboardReady { .. }
            | Message::AgentOperationCancelled(_, _, _)
            | Message::Renamed(_, _)
            | Message::Forked(_, _, _)
            | Message::Deleted(_, _)
            | Message::Closed(_, _)) => self.complete_system(m),
            Message::PromptHistoryRecorded | Message::ModelPreferenceRecorded => {}
            Message::RewindPointsLoaded(key, request, result) => {
                self.rewind_points_loaded(key, request, result)
            }
            Message::WorkspaceDiffLoaded(key, result) => self.workspace_diff_loaded(key, result),
            Message::Rewound(key, mode, result) => self.rewound(key, mode, result),
            Message::ListedWithPreferences(_, _, _) => {}
            m @ (Message::McpReconnected { .. }
            | Message::McpToggled { .. }
            | Message::McpServerSaved { .. }
            | Message::JobPanicked(_, _, _)) => self.complete_mcp_or_panic(m),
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

pub(super) fn format_pending_shell_context(res: &tars_app::application::UserShellResult) -> String {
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

mod lifecycle;
mod mcp_panic;
mod system;
mod work;
