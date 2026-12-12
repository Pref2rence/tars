//! Shared instance permission state, views, and control handles.

use super::approval::{ApprovalReceiver, ApprovalsHub, ClarificationReceiver};
use super::ports::{WorkspaceAppendError, WorkspaceRulesAppender};
use super::rules::{CommandRule, CommandRuleSet, RuleDecision};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use tars_kernel::definition::permission_mode_rank;
use tars_kernel::policy::PermissionMode;

fn clamp_mode(mode: PermissionMode, ceiling: Option<PermissionMode>) -> PermissionMode {
    match ceiling {
        Some(max_mode) if permission_mode_rank(mode) > permission_mode_rank(max_mode) => max_mode,
        _ => mode,
    }
}

struct PermissionStateInner {
    mode: PermissionMode,
    revision: u64,
}

/// Read-only snapshot access to an instance's active permission mode, revision, and command rules.
#[derive(Clone)]
pub struct PermissionView {
    state: Arc<RwLock<PermissionStateInner>>,
    rules: Arc<RwLock<CommandRuleSet>>,
    mode_ceiling: Option<PermissionMode>,
}

impl PermissionView {
    /// Read the current permission mode and revision together consistently.
    pub fn get(&self) -> (PermissionMode, u64) {
        let guard = self.state.read().expect("permission lock");
        (clamp_mode(guard.mode, self.mode_ceiling), guard.revision)
    }

    /// Read the current permission mode.
    pub fn mode(&self) -> PermissionMode {
        self.get().0
    }

    /// Read the current revision number.
    pub fn revision(&self) -> u64 {
        self.get().1
    }

    /// Return the static permission-mode ceiling applied to this view, if derived for a child agent.
    pub fn mode_ceiling(&self) -> Option<PermissionMode> {
        self.mode_ceiling
    }

    /// Snapshot the currently active command rule layers.
    pub fn command_rules(&self) -> CommandRuleSet {
        self.rules.read().expect("command rules lock").clone()
    }
}

/// Backend state for safely appending rules to `<workspace_root>/.tars/permissions.toml`.
#[derive(Clone)]
pub struct WorkspaceRulesBackend {
    /// Canonical workspace root path.
    pub workspace_root: PathBuf,
    /// Domain port used to persist new rules and synchronize workspace trust records.
    pub appender: Arc<dyn WorkspaceRulesAppender>,
    /// Whether the workspace rules file is currently trusted by the user.
    pub trusted: bool,
    /// Exact raw UTF-8 text of `.tars/permissions.toml` last trusted by this session,
    /// or `None` when the file did not exist when trusted/opened.
    pub trusted_raw_text: Option<String>,
}

/// Instance-level hub managing permission mode state, revisions, rules, and approvals.
pub struct PermissionHub {
    state: Arc<RwLock<PermissionStateInner>>,
    approvals: Arc<ApprovalsHub>,
    rules: Arc<RwLock<CommandRuleSet>>,
    workspace_backend: Arc<Mutex<Option<WorkspaceRulesBackend>>>,
    mode_ceiling: Option<PermissionMode>,
}

impl PermissionHub {
    /// Construct a [`PermissionHub`] with empty command rules for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(initial_mode: PermissionMode) -> Self {
        Self::with_rules_and_backend(initial_mode, CommandRuleSet::new(), None)
    }

    /// Construct a [`PermissionHub`] with preloaded command rules and optional workspace persistence backend.
    pub fn with_rules_and_backend(
        initial_mode: PermissionMode,
        rules: CommandRuleSet,
        workspace_backend: Option<WorkspaceRulesBackend>,
    ) -> Self {
        Self::with_shared_approvals(
            initial_mode,
            rules,
            workspace_backend,
            Arc::new(ApprovalsHub::new()),
        )
    }

    /// Construct a [`PermissionHub`] sharing an existing [`ApprovalsHub`].
    pub fn with_shared_approvals(
        initial_mode: PermissionMode,
        rules: CommandRuleSet,
        workspace_backend: Option<WorkspaceRulesBackend>,
        approvals: Arc<ApprovalsHub>,
    ) -> Self {
        Self {
            state: Arc::new(RwLock::new(PermissionStateInner {
                mode: initial_mode,
                revision: 0,
            })),
            approvals,
            rules: Arc::new(RwLock::new(rules)),
            workspace_backend: Arc::new(Mutex::new(workspace_backend)),
            mode_ceiling: None,
        }
    }

    /// Derive a child [`PermissionHub`] sharing this hub's live mode revision,
    /// command rules, workspace rules persistence backend, and approvals channel,
    /// while clamping effective permission evaluations to at most `ceiling`.
    ///
    /// Calling [`Self::derive_child`] on an already-derived hub composes
    /// monotonically (`min(existing_ceiling, ceiling)`). Derived child hubs never
    /// mutate the shared root mode via [`Self::set`].
    pub fn derive_child(&self, ceiling: PermissionMode) -> Self {
        let effective_ceiling = clamp_mode(ceiling, self.mode_ceiling);
        Self {
            state: self.state.clone(),
            approvals: self.approvals.clone(),
            rules: self.rules.clone(),
            workspace_backend: self.workspace_backend.clone(),
            mode_ceiling: Some(effective_ceiling),
        }
    }

    /// Return the static permission-mode ceiling applied to this hub, if derived for a child agent.
    pub fn mode_ceiling(&self) -> Option<PermissionMode> {
        self.mode_ceiling
    }

    /// Return a cloneable read-only [`PermissionView`] of mode, revision, and rules.
    pub fn view(&self) -> PermissionView {
        PermissionView {
            state: self.state.clone(),
            rules: self.rules.clone(),
            mode_ceiling: self.mode_ceiling,
        }
    }

    /// Return `true` when persistent workspace rules saving is currently authorized.
    pub fn can_save_workspace_rule(&self) -> bool {
        self.workspace_backend
            .lock()
            .expect("workspace rules backend lock")
            .as_ref()
            .is_some_and(|backend| backend.trusted)
    }

    /// Mark workspace rules as trusted and install their parsed rule entries.
    pub fn trust_workspace_rules(&self, rules: Vec<CommandRule>, raw_text: String) {
        let mut backend = self
            .workspace_backend
            .lock()
            .expect("workspace rules backend lock");
        if let Some(backend) = backend.as_mut() {
            backend.trusted = true;
            backend.trusted_raw_text = Some(raw_text);
        }
        self.rules
            .write()
            .expect("command rules lock")
            .set_workspace_rules(rules);
    }

    /// Add session-scoped `Allow` command rules for `prefixes`.
    pub fn add_session_rules(&self, prefixes: &[Vec<String>], outside_sandbox: bool) {
        let mut guard = self.rules.write().expect("command rules lock");
        for prefix in prefixes {
            guard.add_session_rule(CommandRule {
                prefix: prefix.clone(),
                decision: RuleDecision::Allow,
                outside_sandbox,
            });
        }
    }

    /// Remove the session-scoped rule at `index`, returning `true` if one existed.
    pub fn remove_session_rule(&self, index: usize) -> bool {
        self.rules
            .write()
            .expect("command rules lock")
            .remove_session_rule(index)
            .is_some()
    }

    /// Clear all session-scoped command rules and return how many were removed.
    pub fn clear_session_rules(&self) -> usize {
        let mut guard = self.rules.write().expect("command rules lock");
        let count = guard.session_rules().len();
        guard.clear_session_rules();
        count
    }

    /// Persist `Allow` rules for `prefixes` through the workspace appender port and update in-memory rules.
    pub fn append_workspace_rules(
        &self,
        prefixes: &[Vec<String>],
        outside_sandbox: bool,
    ) -> Result<(), WorkspaceAppendError> {
        let mut backend_guard = self
            .workspace_backend
            .lock()
            .expect("workspace rules backend lock");
        let Some(backend) = backend_guard.as_mut() else {
            return Err(WorkspaceAppendError::Failed);
        };
        if !backend.trusted {
            return Err(WorkspaceAppendError::Failed);
        }
        let candidate_rules: Vec<CommandRule> = prefixes
            .iter()
            .map(|prefix| CommandRule {
                prefix: prefix.clone(),
                decision: RuleDecision::Allow,
                outside_sandbox,
            })
            .collect();
        let outcome = backend.appender.append_workspace_rules(
            &backend.workspace_root,
            backend.trusted_raw_text.as_deref(),
            &candidate_rules,
        )?;
        backend.trusted_raw_text = Some(outcome.new_raw_text);
        let mut rules_guard = self.rules.write().expect("command rules lock");
        for rule in outcome.added_rules {
            rules_guard.add_workspace_rule(rule);
        }
        Ok(())
    }

    /// Return a cloned snapshot of the active command rule layers.
    pub fn command_rules(&self) -> CommandRuleSet {
        self.rules.read().expect("command rules lock").clone()
    }

    /// Replace the active [`CommandRuleSet`] in tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_rules(&self, rules: CommandRuleSet) {
        *self.rules.write().expect("command rules lock") = rules;
    }

    /// Return the underlying [`ApprovalsHub`] shared with session confirmation prompts.
    pub fn approvals(&self) -> Arc<ApprovalsHub> {
        self.approvals.clone()
    }

    /// Read the active permission mode and monotonic revision counter.
    pub fn get(&self) -> (PermissionMode, u64) {
        let guard = self.state.read().expect("permission lock");
        (clamp_mode(guard.mode, self.mode_ceiling), guard.revision)
    }

    /// Update the active permission mode on a root hub, bumping the revision when it changes.
    ///
    /// On a derived child hub (where [`Self::mode_ceiling`] is `Some`), this is a read-only
    /// no-op returning [`Self::get`] so child handles never mutate the root session's mode.
    pub fn set(&self, mode: PermissionMode) -> (PermissionMode, u64) {
        if self.mode_ceiling.is_some() {
            return self.get();
        }
        let mut guard = self.state.write().expect("permission lock");
        if guard.mode != mode {
            guard.mode = mode;
            guard.revision += 1;
        }
        (guard.mode, guard.revision)
    }

    /// Connect the active approval request receiver.
    pub fn connect_approvals(&self) -> ApprovalReceiver {
        self.approvals.connect()
    }

    /// Connect the active clarification request receiver.
    pub fn connect_clarifications(&self) -> ClarificationReceiver {
        self.approvals.connect_clarifications()
    }
}
