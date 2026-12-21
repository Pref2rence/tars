use super::Clock;
use super::jobs::Message;
use crate::{
    input::{self, FolderTrustWizard},
    options::Options,
    transcript::Rows,
};
use ratatui_textarea::TextArea;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tars_app::application::SessionHost;
use tokio::task::JoinSet;

// Limits UI-owned in-flight work/results; core separately limits active instances.

mod entry;
mod guards;
mod prompts;
mod shell_card;
mod trust_prompts;

#[cfg(test)]
pub(crate) use crate::text::CONFIRM_GUARD_WINDOW;
pub(crate) use crate::text::GuardWindow;
pub(crate) use entry::Entry;
pub(crate) use prompts::{
    Key, MAX_CLARIFICATION_CUSTOM_CHARS, MAX_INPUT_HISTORY, MAX_JOBS, MAX_QUEUED_PROMPTS,
    PendingApproval, PendingClarification, PromptKind, VisibleApproval,
};
pub(crate) use shell_card::{
    ArchivedLiveEpisode, ChildAgentLiveState, QueuedPrompt, ScrollAnchor, UserShellCard,
};
use trust_prompts::{VisibleWorkspaceTrust, VisibleWorkspaceTrustKind};
pub(crate) use trust_prompts::{
    WorkspaceAgentsTrustPrompt, WorkspaceConfigTrustPrompt, WorkspaceMcpTrustPrompt,
    WorkspaceRulesTrustPrompt, WorkspaceTrustLine, WorkspaceTrustLineKind,
};

pub(crate) enum Confirmation {
    Quit { has_drafts: bool, has_queue: bool },
    Close { has_draft: bool, has_queue: bool },
    Discard,
    DeleteSession { id: String, label: String },
}

/// Floating `@` workspace path completion popup state anchored above the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InlineCandidate {
    pub(crate) name: String,
    pub(crate) is_dir: bool,
    pub(crate) description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AtPopupState {
    pub(crate) skills: bool,
    pub(crate) attachment_root: Option<PathBuf>,
    pub(crate) query: String,
    pub(crate) candidates: Vec<InlineCandidate>,
    pub(crate) selected: usize,
    pub(crate) line_idx: usize,
    pub(crate) token_start: usize,
    pub(crate) cursor_byte: usize,
}

impl AtPopupState {
    pub(crate) fn image_selected(&self) -> bool {
        self.attachment_root.is_some()
            && self.candidates.get(self.selected).is_some_and(|c| {
                !c.is_dir
                    && std::path::Path::new(&c.name)
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| {
                            matches!(
                                s.to_ascii_lowercase().as_str(),
                                "png" | "jpg" | "jpeg" | "gif" | "webp"
                            )
                        })
            })
    }
}

/// In-conversation search bar state over wrapped transcript lines (`history_rows` + `rows`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FindState {
    pub(crate) query: String,
    pub(crate) editing: bool,
    pub(crate) matches: Vec<usize>,
    pub(crate) current: usize,
}

/// Incremental reverse prompt history search (`Ctrl-R`) bar state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistorySearchState {
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) current_workspace_only: bool,
    pub(crate) saved_draft: String,
    pub(crate) saved_cursor: (usize, usize),
}

pub(crate) struct PendingExternalEdit {
    pub(crate) key: Key,
    pub(crate) initial: String,
}
/// Injectable clipboard writer callback for capturing OSC 52 payloads in tests.
pub(crate) type ClipboardSink = Box<dyn FnMut(&[u8]) -> std::io::Result<()> + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextSelectionPoint {
    pub(crate) line: usize,
    pub(crate) col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextSelection {
    pub(crate) anchor: TextSelectionPoint,
    pub(crate) active: TextSelectionPoint,
    pub(crate) dragging: bool,
}

impl TextSelection {
    pub(crate) fn ordered(self) -> (TextSelectionPoint, TextSelectionPoint) {
        if (self.anchor.line, self.anchor.col) <= (self.active.line, self.active.col) {
            (self.anchor, self.active)
        } else {
            (self.active, self.anchor)
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        self.anchor == self.active
    }
}
/// Injectable terminal notification sink used by tests to capture notifications without a TTY.
pub(crate) type NotificationSink =
    Box<dyn FnMut(crate::terminal::NotificationProtocol, &str, &str) -> std::io::Result<()> + Send>;

pub(crate) struct App {
    pub host: SessionHost,
    pub options: Options,
    pub entries: Vec<Entry>,
    pub selected: usize,
    pub folder_trust: Option<FolderTrustWizard>,
    pub(crate) trusted_workspace: Option<PathBuf>,
    pub(crate) trusted_workspace_raw: Option<PathBuf>,
    pub(crate) initial_cwd: Option<PathBuf>,
    pub confirmation: Option<Confirmation>,
    pub panel: Option<super::commands::Panel>,
    pub picker_parents: Vec<super::commands::Panel>,
    pub viewport_height: usize,
    pub notice: String,
    pub quitting: bool,
    pub exit_reports: Vec<String>,
    pub(super) jobs: JoinSet<Message>,
    pub(super) listing: bool,
    pub(crate) view_width: u16,
    pub(crate) view_height: u16,
    /// Screen rectangle of the last drawn conversation area, for mouse hit testing.
    pub(crate) transcript_hit_rect: std::cell::Cell<ratatui::layout::Rect>,
    /// One thinking hit per conversation row last drawn, parallel to the screen rows.
    pub(crate) transcript_hits: std::cell::RefCell<Vec<Option<crate::transcript::RowHit>>>,
    /// Conversation row index rendered at `transcript_hit_rect.y`.
    pub(crate) transcript_viewport_start: std::cell::Cell<usize>,
    /// Best-effort vertical scroll offset of the focused composer editor, kept
    /// in sync from the rendered caret so IME anchoring stays correct.
    pub(crate) composer_scroll_top: std::cell::Cell<u16>,
    /// Logical conversation row index for each visible screen row in `transcript_hit_rect` (`None` for non-transcript rows).
    pub(crate) transcript_row_indices: std::cell::RefCell<Vec<Option<usize>>>,
    /// Screen row range + target scroll row for a sticky pinned user prompt card.
    pub(crate) sticky_prompt_target: std::cell::Cell<Option<StickyPromptTarget>>,
    /// Active or recently finalized conversation drag selection.
    pub(crate) text_selection: Option<TextSelection>,
    pub(crate) too_small: bool,
    pub(crate) dirty: bool,
    pub(crate) done: bool,
    pub(super) progress_cursor: usize,
    pub(crate) clock: Clock,
    pub(crate) last_visible_approval: Option<VisibleApproval>,
    pub(crate) approval_guard: GuardWindow,
    pub(super) last_visible_workspace_trust: Option<VisibleWorkspaceTrust>,
    pub(crate) workspace_trust_guard: GuardWindow,
    /// The startup environment check; `None` once the main screen is reached.
    pub(crate) startup: Option<super::startup::Startup>,
    /// The checks and the installation the startup splash draws from.
    pub(crate) startup_backend: Arc<dyn super::startup::StartupBackend>,
    /// Shortened by tests so the timeout path needs no real wait.
    #[cfg(test)]
    pub(crate) test_startup_timeout: std::time::Duration,
    /// The probed sandbox, kept for `/status`.
    pub(crate) sandbox: Option<super::startup::SandboxCheck>,
    /// Raw 5-dimension sandbox status reused by `/doctor` without re-probing.
    pub(crate) sandbox_status: Option<tars_sandbox::SandboxStatus>,
    /// The resolved external tools bound to every session host this TUI opens.
    pub(crate) external_tools: Option<tars_tools::external_tools::ExternalTools>,
    /// Why search cannot work, when the startup check found a reason.
    pub(crate) search_reason: Option<String>,
    /// User-level permissions file path (`~/.tars/permissions.toml`), or `None` when `--no-config`.
    pub(crate) user_rules_path: Option<std::path::PathBuf>,
    /// Isolated credentials file path (`~/.tars/credentials.toml`), or `None` when `--no-config`.
    pub(crate) credentials_path: Option<std::path::PathBuf>,
    /// Cached read-only credential entry names for `/new` status badge and `/provider`.
    pub(crate) credential_store_cache: super::provider::CredentialStoreCache,
    /// Whether startup workspace validation failed (blocks auto-opening sessions after `/provider`).
    pub(crate) invalid_startup_workspace: bool,
    /// Deferred external `$EDITOR` request executed by `runner::run` outside `EventStream`.
    pub(crate) pending_external_edit: Option<PendingExternalEdit>,
    /// Whether the startup action (`Default`, `-c`, `-r`) still awaits initial `list()`.
    pub(crate) startup_action_pending: bool,
    /// Deferred `/resume <selector>` target resolved once `list()` completes.
    pub(crate) pending_resume_selector: Option<String>,
    /// Spinner animation frame counter incremented every 100 ms while active.
    pub(crate) spinner_tick: u64,
    /// Sub-tick toggle (50 ms interval) so `spinner_tick` advances every 2nd tick.
    pub(crate) tick_phase: u8,
    /// Monotonic generation bumped on session deletes to guard stale `list()` results.
    pub(crate) list_generation: u64,
    /// Deleted session IDs kept until a `list()` spawned after the delete settles.
    pub(crate) recently_deleted: HashSet<String>,
    /// Optional injectable clipboard sink used by tests to capture OSC 52 writes without a TTY.
    pub(crate) clipboard_sink: Option<ClipboardSink>,
    /// Injectable system clipboard binary image reader (default spawns platform tool).
    pub(crate) clipboard_image_reader: input::image::ClipboardImageReader,
    /// Injectable system clipboard UTF-8 text reader (default spawns platform tool).
    pub(crate) clipboard_text_reader: input::image::ClipboardTextReader,
    /// Scratch composer used when no session entry exists yet.
    pub(crate) scratch_editor: TextArea<'static>,
    /// Collapsed large-paste chips for [`App::scratch_editor`].
    pub(crate) scratch_paste_store: input::PasteStore,
    /// Timestamp when `Ctrl+C` last cancelled active work or cleared pending approvals.
    pub(crate) last_ctrl_c_cancel_at: Option<Instant>,
    /// Whether an idle `Ctrl+C` inside the post-cancel grace window has armed exit.
    pub(crate) ctrl_c_exit_armed: bool,
    /// Floating `@` workspace file completion popup state.
    pub(crate) at_popup: Option<AtPopupState>,
    /// In-conversation search bar state (`/find` / `Ctrl+F`).
    pub(crate) find: Option<FindState>,
    /// Cached cross-session persistent prompt history (newest-first).
    pub(crate) history_cache: Vec<tars_app::application::PromptHistoryItem>,
    /// Workspace root used when loading `history_cache`.
    pub(crate) history_cache_workspace: Option<PathBuf>,
    /// Monotonic sequence guarding out-of-order `PromptHistoryLoaded` replies.
    pub(crate) history_loading_seq: u64,
    /// Incremental reverse prompt history search (`Ctrl-R`) bar state.
    pub(crate) history_search: Option<HistorySearchState>,
    /// Whether the composer is currently in `!` / `!!` user shell mode.
    pub(crate) shell_mode: bool,
    /// Whether streaming reasoning preview stays expanded during body text and >6 rows.
    pub(crate) show_thinking: bool,
    /// Terminal desktop notification mode (`/notify`).
    pub(crate) notification_mode: crate::terminal::NotificationMode,
    /// Optional injectable notification sink used by tests.
    pub(crate) notification_sink: Option<NotificationSink>,
    /// Tracks trust cards that already emitted an activation notification.
    pub(super) notified_workspace_trust: HashSet<(String, u64, VisibleWorkspaceTrustKind)>,
    /// Cached custom Markdown slash commands discovered from user and trusted workspace dirs.
    pub(crate) custom_commands: tars_catalog::commands::CommandDiscovery,
    /// Remembered interactive `reasoning_effort` preferences keyed by model identifier.
    pub(crate) model_reasoning_preferences: std::collections::BTreeMap<String, String>,
    /// Monotonic counter incremented whenever `/provider` saves config/credential changes.
    pub(crate) provider_config_generation: u64,
    /// Configured or runtime-selected TUI theme mode (`auto`, `dark`, `light`, `high-contrast`).
    pub(crate) theme_mode: crate::theme::ThemeMode,
    /// Terminal background polarity detected at startup (`true` = dark, `false` = light).
    pub(crate) detected_terminal_dark: bool,
}
/// Screen row range (`row_start..row_end`) and scroll target for a sticky pinned user prompt card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StickyPromptTarget {
    pub(crate) row_start: usize,
    pub(crate) row_end: usize,
    pub(crate) block_start: usize,
}

impl App {
    pub fn new(options: Options) -> Self {
        let user_rules_path = options
            .config
            .config_dir()
            .map(|dir| dir.join("permissions.toml"));
        let credentials_path = options.credentials_path.clone();
        let theme_mode = crate::theme::ThemeMode::from_config(options.config.tui_theme());
        let host = SessionHost::new(Some(options.store.clone()))
            .with_user_rules_path(user_rules_path.clone())
            .with_credentials_path(credentials_path.clone())
            .with_model_profiles(options.config.model_profiles())
            .with_web_search_config(options.config.web_search().cloned())
            .with_session_id_header(options.config.session_id_header().map(str::to_owned))
            .with_coordinator_config(options.config.coordinator())
            .with_ask_user_enabled(true);
        let startup_backend: Arc<dyn super::startup::StartupBackend> =
            Arc::new(super::startup::ProcessBackend::new(options.config.clone()));
        let notice = if let Some(warning) = options.config.warnings().first() {
            warning.chars().take(120).collect()
        } else {
            options
                .config_path
                .as_ref()
                .map(|path| format!("Config: {} · F2 new / F3 open", path.display()))
                .unwrap_or_else(|| "F2 creates a session. F3 opens the selection.".into())
        };
        let mut app = Self {
            host,
            options,
            entries: Vec::new(),
            selected: 0,
            folder_trust: None,
            trusted_workspace: None,
            trusted_workspace_raw: None,
            initial_cwd: std::env::current_dir().ok(),
            confirmation: None,
            panel: None,
            picker_parents: Vec::new(),
            viewport_height: 12,
            notice,
            quitting: false,
            exit_reports: Vec::new(),
            jobs: JoinSet::new(),
            listing: false,
            view_width: 80,
            view_height: 24,
            transcript_hit_rect: std::cell::Cell::new(ratatui::layout::Rect::default()),
            transcript_hits: std::cell::RefCell::new(Vec::new()),
            transcript_viewport_start: std::cell::Cell::new(0),
            composer_scroll_top: std::cell::Cell::new(0),
            transcript_row_indices: std::cell::RefCell::new(Vec::new()),
            sticky_prompt_target: std::cell::Cell::new(None),
            text_selection: None,
            too_small: false,
            dirty: true,
            done: false,
            progress_cursor: 0,
            clock: Clock::real(),
            last_visible_approval: None,
            approval_guard: GuardWindow::new(),
            last_visible_workspace_trust: None,
            workspace_trust_guard: GuardWindow::new(),
            startup: None,
            startup_backend,
            #[cfg(test)]
            test_startup_timeout: super::startup::STARTUP_TIMEOUT,
            sandbox: None,
            sandbox_status: None,
            external_tools: None,
            search_reason: None,
            user_rules_path,
            credentials_path: credentials_path.clone(),
            credential_store_cache: if credentials_path.is_none() {
                super::provider::CredentialStoreCache::Unavailable
            } else {
                super::provider::CredentialStoreCache::Unknown
            },
            invalid_startup_workspace: false,
            pending_external_edit: None,
            startup_action_pending: true,
            pending_resume_selector: None,
            spinner_tick: 0,
            tick_phase: 0,
            list_generation: 0,
            recently_deleted: HashSet::new(),
            clipboard_sink: None,
            clipboard_image_reader: input::image::default_clipboard_image_reader(),
            clipboard_text_reader: input::image::default_clipboard_text_reader(),
            scratch_editor: input::editor(),
            scratch_paste_store: input::PasteStore::default(),
            last_ctrl_c_cancel_at: None,
            ctrl_c_exit_armed: false,
            at_popup: None,
            find: None,
            history_cache: Vec::new(),
            history_cache_workspace: None,
            history_loading_seq: 0,
            history_search: None,
            shell_mode: false,
            show_thinking: false,
            notification_mode: crate::terminal::NotificationMode::from_env(),
            notification_sink: None,
            notified_workspace_trust: HashSet::new(),
            custom_commands: tars_catalog::commands::CommandDiscovery::default(),
            model_reasoning_preferences: std::collections::BTreeMap::new(),
            provider_config_generation: 0,
            theme_mode,
            detected_terminal_dark: true,
        };
        app.refresh_custom_commands();
        app
    }

    /// Resolve the active [`Theme`](crate::theme::Theme) from `theme_mode` and
    /// `detected_terminal_dark`.
    pub(crate) fn theme(&self) -> crate::theme::Theme {
        crate::theme::Theme::for_mode(self.theme_mode, self.detected_terminal_dark)
    }

    /// Update the detected terminal background polarity and invalidate cached styled rows.
    pub(crate) fn set_detected_terminal_dark(&mut self, detected_dark: bool) {
        self.detected_terminal_dark = detected_dark;
        if detected_dark
            && self.theme_mode == crate::theme::ThemeMode::Light
            && self.notice.is_empty()
        {
            self.notice =
                "Light theme active on dark terminal; run /theme auto or /theme dark for contrast"
                    .into();
        }
        self.refresh_theme_caches();
    }

    /// Invalidate or immediately re-wrap cached styled transcript rows and turn-error lines
    /// so runtime `/theme` switches recolor existing messages without waiting for new turns.
    pub(crate) fn refresh_theme_caches(&mut self) {
        let theme = self.theme();
        let width = self.view_width;
        for entry in &mut self.entries {
            if entry.rows.is_some() {
                if entry.transcript.text.len() <= 64 * 1024 && width > 0 {
                    entry.rows = Some(Rows::wrap_with_thinking(
                        entry.transcript.clone(),
                        width,
                        &theme,
                        &entry.thinking,
                    ));
                } else {
                    entry.rows = None;
                }
            }
            if entry.history_rows.is_some() {
                if let Some(history) = entry.history.display() {
                    if history.text.len() <= 64 * 1024 && width > 0 {
                        entry.history_rows = Some(Rows::wrap_with_thinking(
                            history,
                            width,
                            &theme,
                            &entry.thinking,
                        ));
                    } else {
                        entry.history_rows = None;
                    }
                } else {
                    entry.history_rows = None;
                }
            }
            if entry.preview.is_active() && width > 0 {
                entry.live_view_width = width;
                entry.preview.layout_with_theme(width, &theme);
            }
            if entry.last_turn_error.is_some() {
                entry.rebuild_turn_error_lines(width, &theme);
            }
            if !entry.user_shell_cards.is_empty() {
                entry.rebuild_user_shell_lines(width, &theme);
            }
        }
        self.dirty = true;
    }

    /// Clear transient session-scoped UI overlays (`at_popup`, `find`, `history_search`, and `shell_mode`)
    /// on view/session switch.
    pub(crate) fn clear_session_overlays(&mut self) {
        self.at_popup = None;
        self.shell_mode = false;
        self.text_selection = None;
        let had_find = self.find.take().is_some();
        let had_history_search = self.history_search.take().is_some();
        if had_find || had_history_search {
            self.refresh_viewport_height();
        }
    }

    pub(crate) fn active_editor(&self) -> &TextArea<'static> {
        self.entries
            .get(self.selected)
            .map_or(&self.scratch_editor, |entry| &entry.editor)
    }

    pub(crate) fn active_editor_mut(&mut self) -> &mut TextArea<'static> {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            &mut entry.editor
        } else {
            &mut self.scratch_editor
        }
    }

    pub(crate) fn scratch_has_text_draft(&self) -> bool {
        self.scratch_editor
            .lines()
            .iter()
            .any(|line| !line.is_empty())
            || !self.scratch_paste_store.is_empty()
    }

    pub(crate) fn has_active_text_draft(&self) -> bool {
        self.entries
            .get(self.selected)
            .map_or_else(|| self.scratch_has_text_draft(), Entry::has_text_draft)
    }

    pub(crate) fn expand_active_draft(&self, text: &str) -> String {
        if let Some(entry) = self.entries.get(self.selected) {
            entry.paste_store.expand(text)
        } else {
            self.scratch_paste_store.expand(text)
        }
    }

    pub(crate) fn clear_active_paste_store(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.paste_store.clear();
        } else {
            self.scratch_paste_store.clear();
        }
    }

    pub(crate) fn emit_notification(&mut self, title: &str, body: &str) {
        let Some(protocol) = self.notification_mode.resolve() else {
            return;
        };
        if let Some(sink) = self.notification_sink.as_mut() {
            let _ = sink(protocol, title, body);
        } else {
            let _ = crate::terminal::write_terminal_notification(protocol, title, body);
        }
    }

    pub(crate) fn write_clipboard(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.len() > crate::terminal::MAX_OSC52_RAW_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "clipboard payload exceeds 1 MiB limit",
            ));
        }
        if let Some(sink) = self.clipboard_sink.as_mut() {
            sink(bytes)
        } else {
            let osc_res = crate::terminal::write_osc52_clipboard(bytes);
            let is_ssh = std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty())
                || std::env::var_os("SSH_TTY").is_some_and(|v| !v.is_empty());
            if !is_ssh && crate::input::image::write_system_clipboard_text(bytes).is_ok() {
                return Ok(());
            }
            osc_res
        }
    }
    pub(super) fn entry_mut(&mut self, key: &Key) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|entry| entry.key == *key)
    }
    /// A pending confirmation needs room for its title, body and hint; below
    /// that size its decisions are not offered at all.
    pub(crate) fn refresh_size_flags(&mut self) {
        let width = self.view_width.saturating_add(4);
        let theme = self.theme();
        for entry in &mut self.entries {
            entry.refresh_turn_error_lines(self.view_width, &theme);
            entry.refresh_user_shell_lines(self.view_width, &theme);
        }
        let pending = self.entries.get(self.selected).is_some_and(|entry| {
            entry.workspace_rules_trust.is_some()
                || entry.workspace_agents_trust.is_some()
                || entry.workspace_mcp_trust.is_some()
                || entry.workspace_config_trust.is_some()
                || entry.has_pending_prompt()
        });
        let approval_visible = pending
            && self.panel.is_none()
            && self.folder_trust.is_none()
            && self.confirmation.is_none();
        let minimum_height = if approval_visible { 19 } else { 12 };
        self.too_small = width < 30 || self.view_height < minimum_height;
    }
    pub(super) fn refresh_viewport_height(&mut self) {
        if self.view_height > 0 {
            self.viewport_height = crate::app::layout::conversation_height(
                self.view_height,
                self.view_width.saturating_add(4),
                self,
            );
        }
    }
    pub(super) fn capacity(&mut self) -> bool {
        if self.jobs.len() >= MAX_JOBS {
            self.notice = "Background operation capacity reached; retry after completion".into();
            false
        } else {
            true
        }
    }
}
