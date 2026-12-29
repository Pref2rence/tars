use super::super::CoordinatorSettings;
use super::errors::ApplicationError;
use causa::kernel::{BlockContent, BlockId, BlockMeta, Context, ContextBlock, ToolChange};
use std::sync::Arc;
use tars_catalog::agents::{AgentDiscovery, AgentRegistry, ModelProfile, WorkspaceAgentsReport};
use tars_context::prelude::{
    PreludeBudgetConfig, PreludeDiagnostic, PreludeError, PreludeRuntimeState,
    build_initial_prelude_with_registries, discover_skills_for_prelude, has_prelude,
};
use tars_execution::session::{ConversationId, WorkRef};
use tars_kernel::definition::SessionDefinition;
use tars_store_sqlite::StoreError;

/// Opaque address of one instance on one host; a reopened conversation differs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionTarget {
    pub(in crate::application) host: uuid::Uuid,
    pub(in crate::application) generation: uuid::Uuid,
    pub(in crate::application) conversation_id: ConversationId,
}
impl SessionTarget {
    /// Stable conversation identity, independent of the active instance.
    pub fn conversation_id(&self) -> &ConversationId {
        &self.conversation_id
    }
}

/// Fixed creation input and identities, reusable after a cancelled wait.
#[derive(Clone, Debug)]
pub struct PreparedCreate {
    pub(in crate::application) conversation_id: ConversationId,
    pub(in crate::application) commit_id: String,
    pub(in crate::application) definition: SessionDefinition,
    pub(in crate::application) context: Context,
    pub(in crate::application) persistent: bool,
    pub(in crate::application) prelude_diagnostics: Vec<PreludeDiagnostic>,
    pub(in crate::application) skill_registry: Option<tars_catalog::skills::SkillRegistry>,
    pub(in crate::application) client_mcp: Vec<tars_extensions::mcp::ClientMcp>,
    pub(in crate::application) media_blobs: Vec<(String, Vec<u8>)>,
}
impl PreparedCreate {
    /// Attach explicitly authorized client servers for this opening only.
    pub fn with_client_mcp(mut self, clients: Vec<tars_extensions::mcp::ClientMcp>) -> Self {
        self.client_mcp = clients;
        self
    }
    /// Prepare a durable initial snapshot before any asynchronous operation.
    pub fn persistent(definition: SessionDefinition, context: Context) -> Self {
        Self::new(definition, context, true, Vec::new(), None)
    }
    /// Prepare a temporary conversation with no implicit store writes.
    pub fn transient(definition: SessionDefinition, context: Context) -> Self {
        Self::new(definition, context, false, Vec::new(), None)
    }
    /// Prepare a durable initial snapshot with unified prelude injection when
    /// `imported_context` does not already begin with prelude blocks.
    pub fn prepare_persistent(
        definition: SessionDefinition,
        imported_context: Option<Context>,
    ) -> Result<Self, PreludeError> {
        Self::prepare(definition, imported_context, true)
    }
    /// Prepare a temporary conversation with unified prelude injection when
    /// `imported_context` does not already begin with prelude blocks.
    pub fn prepare_transient(
        definition: SessionDefinition,
        imported_context: Option<Context>,
    ) -> Result<Self, PreludeError> {
        Self::prepare(definition, imported_context, false)
    }
    fn prepare(
        definition: SessionDefinition,
        imported_context: Option<Context>,
        persistent: bool,
    ) -> Result<Self, PreludeError> {
        let base_context = imported_context.unwrap_or_default();
        let state = PreludeRuntimeState::from_definition(
            &definition,
            definition.initial_permission_mode(),
            persistent,
        );
        let (registry, mut diagnostics) = discover_skills_for_prelude(&definition.prelude, &state);
        let (agent_registry, agent_diagnostics) = if definition.prelude.agents_enabled {
            let discovery = AgentDiscovery::discover_non_workspace(
                definition.prelude.config_dir.as_deref(),
                &definition.prelude.agent_dirs,
            );
            let diags: Vec<PreludeDiagnostic> = discovery
                .diagnostics
                .into_iter()
                .map(PreludeDiagnostic::from)
                .collect();
            (discovery.registry, diags)
        } else {
            (AgentRegistry::new(), Vec::new())
        };
        diagnostics.extend(agent_diagnostics);
        if has_prelude(base_context.blocks()) {
            return Ok(Self::new(
                definition,
                base_context,
                persistent,
                Vec::new(),
                Some(registry),
            ));
        }
        let include_load_skill = definition.prelude.skills_enabled && !registry.is_empty();
        let budget = prelude_budget_config(&definition, persistent, include_load_skill);
        let initial = build_initial_prelude_with_registries(
            &definition.prelude,
            &state,
            &budget,
            registry,
            agent_registry,
            &std::collections::BTreeMap::new(),
            diagnostics,
        )?;
        let mut blocks = initial.blocks;
        blocks.extend(base_context.into_blocks());
        let context =
            Context::from_blocks(blocks).expect("fresh prelude blocks have unique block ids");
        Ok(Self::new(
            definition,
            context,
            persistent,
            initial.diagnostics,
            Some(initial.registry),
        ))
    }
    fn new(
        definition: SessionDefinition,
        context: Context,
        persistent: bool,
        prelude_diagnostics: Vec<PreludeDiagnostic>,
        skill_registry: Option<tars_catalog::skills::SkillRegistry>,
    ) -> Self {
        Self {
            conversation_id: uuid::Uuid::now_v7().to_string().into(),
            commit_id: uuid::Uuid::now_v7().to_string(),
            definition,
            context,
            persistent,
            prelude_diagnostics,
            skill_registry,
            client_mcp: Vec::new(),
            media_blobs: Vec::new(),
        }
    }
    /// Attach verified sidecar media blobs (e.g. from [`crate::material::load_with_media`])
    /// to seed the session's media vault when created.
    pub fn with_media_blobs(
        mut self,
        blobs: &std::collections::BTreeMap<String, Vec<u8>>,
    ) -> Result<Self, tars_context::media::MediaError> {
        let mut verified = Vec::with_capacity(blobs.len());
        for (reference, bytes) in blobs {
            tars_context::media::verify_managed_blob(reference, bytes)?;
            verified.push((reference.clone(), bytes.clone()));
        }
        self.media_blobs = verified;
        Ok(self)
    }
    /// Read the identity allocated synchronously by preparation.
    pub fn conversation_id(&self) -> &ConversationId {
        &self.conversation_id
    }
    /// Read the prepared session definition.
    pub fn definition(&self) -> &SessionDefinition {
        &self.definition
    }
    /// Read the prepared initial `Context`.
    pub fn context(&self) -> &Context {
        &self.context
    }
    /// Non-fatal prelude diagnostics collected during preparation.
    pub fn prelude_diagnostics(&self) -> &[PreludeDiagnostic] {
        &self.prelude_diagnostics
    }
}

pub(crate) fn prelude_budget_config(
    definition: &SessionDefinition,
    persistent: bool,
    include_load_skill: bool,
) -> PreludeBudgetConfig {
    let command_settings = definition.effective_command_settings().unwrap_or_default();
    let write_limits = definition.write_limits.unwrap_or_default();
    let mut tools: Vec<causa::kernel::ToolDefinition> = definition
        .tools
        .iter()
        .map(|&kind| {
            tars_tools::workspace_tool_definition(
                kind,
                &definition.tool_limits,
                &write_limits,
                command_settings,
            )
        })
        .collect();
    if definition
        .tools
        .contains(&tars_kernel::definition::WorkspaceTool::RunCommand)
    {
        tools.push(tars_tools::read_command_output_tool_definition());
        tools.push(tars_tools::stop_command_tool_definition());
    }
    if persistent {
        tools.push(tars_context::compact::recall::recall_tool_definition());
    }
    if include_load_skill {
        tools.push(tars_catalog::skills::load_skill_tool_definition());
    }
    if definition.prelude.agents_enabled {
        tools.extend(tars_execution::collaboration::collaboration_tool_definitions());
    }
    let folded_tool_declaration_estimate = if tools.is_empty() {
        0
    } else {
        let block = ContextBlock::new(
            BlockId::new(uuid::Uuid::nil()),
            BlockContent::ToolChange(ToolChange::between(&[], &tools)),
            BlockMeta::default(),
        );
        let bytes = serde_json::to_vec(&block)
            .map(|v| u64::try_from(v.len()).unwrap_or(u64::MAX))
            .unwrap_or(u64::MAX);
        tars_context::compact::estimate::estimate_bytes(bytes)
    };
    PreludeBudgetConfig {
        context_window: definition.context_window,
        compact_threshold: definition.compact_threshold,
        folded_tool_declaration_estimate,
    }
}

/// Host resource bounds; these bound counts, not total retained memory.
#[derive(Clone, Debug)]
pub struct HostOptions {
    /// Opening, active, blocked and closing slots together; must be positive.
    pub max_active_sessions: usize,
    /// Maximum concurrently running blocking storage operations; must be positive.
    pub max_storage_operations: usize,
    /// Whether opening a session connects the MCP servers its definition names.
    /// A host that only saves or repairs definitions turns this off so it
    /// starts no server processes; its sessions then offer only built-in tools.
    pub connect_mcp_servers: bool,
    /// Optional path to the user-level permissions rules file (`permissions.toml`).
    /// Defaults to `None` so hosts without explicit configuration stay isolated
    /// from the process user's `~/.tars/permissions.toml`.
    pub user_rules_path: Option<std::path::PathBuf>,
    /// Optional path to the isolated credentials store file (`credentials.toml`).
    /// Defaults to `None` so hosts without explicit configuration stay isolated
    /// from the process user's `~/.tars/credentials.toml`.
    pub credentials_path: Option<std::path::PathBuf>,
    /// Multi-agent coordinator limits and event scheduling configuration.
    pub coordinator: CoordinatorSettings,
    /// Optional validated client `[web_search]` configuration.
    pub web_search: Option<tars_kernel::definition::WebSearchConfig>,
    /// Optional HTTP header name used to send the active session/agent id on model requests.
    pub session_id_header: Option<String>,
    /// Authorized named model profiles selectable via `spawn_agent` `model.profile`.
    pub model_profiles: std::collections::BTreeMap<String, ModelProfile>,
    /// Whether `<workspace_root>/.tars/mcp.json` should be trusted and persisted on open.
    pub trust_workspace_mcp: bool,
    /// Whether `<workspace_root>/.tars/workspace.toml` should be trusted and persisted on open.
    pub trust_workspace_config: bool,
    /// Whether the built-in `ask_user` interactive clarification tool is enabled for sessions.
    ///
    /// Defaults to `false` so headless/non-interactive callers and minimal fixtures remain unaffected.
    pub ask_user_enabled: bool,
}
impl Default for HostOptions {
    fn default() -> Self {
        Self {
            max_active_sessions: 32,
            max_storage_operations: 4,
            connect_mcp_servers: true,
            user_rules_path: None,
            credentials_path: None,
            coordinator: CoordinatorSettings::default(),
            web_search: None,
            session_id_header: Some(tars_config::Config::DEFAULT_SESSION_ID_HEADER.to_owned()),
            model_profiles: std::collections::BTreeMap::new(),
            trust_workspace_mcp: false,
            trust_workspace_config: false,
            ask_user_enabled: false,
        }
    }
}

/// Instance lifecycle independent of execution and persistence state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// Resource resolution or initial commit is in progress.
    Opening,
    /// Initial commit needs confirmation or retry; no handle is published.
    InitializationBlocked,
    /// Instance accepts new work if execution and save gates allow it.
    Open,
    /// Explicit close is in progress or blocked.
    Closing,
    /// Instance was released; retained observations remain readable.
    Closed,
    /// Abnormal owner or worker failure; no new work may start.
    Faulted,
    /// Opening failed before initial commit, and the slot was removed.
    Failed,
}

/// Material generation strictly bound to `(SessionTarget, agent_id, generation)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaterialVersion {
    /// Exact active session instance target.
    pub target: SessionTarget,
    /// Canonical agent identifier within that session (equals `session_id` for the entry agent).
    pub agent_id: String,
    /// Monotonic in-memory material generation for this agent.
    pub generation: u64,
}

/// An owned, versioned material copy for controlled edits or explicit export.
#[derive(Clone, Debug)]
pub struct MaterialSnapshot {
    /// Version required by an atomic replacement edit.
    pub version: MaterialVersion,
    /// Current idle materials.
    pub context: Context,
    /// Rewrite record index matching this Context, in creation order.
    pub history: Vec<tars_context::compact::HistoryRecordEntry>,
}

impl MaterialSnapshot {
    /// Return a copy of the Context with history references detached for export.
    pub fn detached_context(&self) -> Context {
        crate::material::detach_history_references(&self.context, &self.history)
    }
}

/// Independent persistence outcome; never rewrites the low-level work result.
#[derive(Clone, Debug)]
pub enum SaveStatus {
    /// Temporary session with no automatic storage.
    NotTracked,
    /// Actual materials match a confirmed persistent revision.
    Saved {
        /// Store revision confirmed by the current writer.
        revision: u64,
        /// Material generation represented by that revision.
        material_version: MaterialVersion,
    },
    /// Work or edit changed materials and its fixed snapshot is being prepared.
    Dirty {
        /// Last confirmed revision, absent for a new record.
        base_revision: Option<u64>,
        /// Generation to be saved.
        material_version: MaterialVersion,
    },
    /// One immutable commit is in flight.
    Saving {
        /// Fixed identity reused on confirmation and retry.
        commit_id: String,
        /// Last confirmed revision.
        base_revision: Option<u64>,
        /// Generation represented by the pending snapshot.
        material_version: MaterialVersion,
    },
    /// Original pending snapshot is retained for confirmation or retry.
    SaveBlocked {
        /// Structured storage error without string parsing.
        error: Arc<StoreError>,
        /// Identity of the retained immutable commit.
        commit_id: String,
        /// Generation represented by that commit.
        material_version: MaterialVersion,
    },
}

/// Workspace-level command rules status observed when opening or creating a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRulesReport {
    /// Untrusted `allow` rules currently ignored until the user trusts the file.
    pub allow_rules: Vec<tars_governance::CommandRule>,
    /// Path to `<canonical_workspace_root>/.tars/permissions.toml`, when a workspace is configured.
    pub file_path: Option<std::path::PathBuf>,
    /// Previously trusted file text from the Store when the workspace file changed.
    pub previous_trusted_text: Option<String>,
    /// Unified diff between `previous_trusted_text` and the current file text, when changed.
    pub diff: Option<String>,
    /// Whether this session has a Store that can persist workspace trust.
    pub can_trust: bool,
    /// Whether the workspace rules file is currently trusted (also `true` when absent).
    pub trusted: bool,
}

impl Default for WorkspaceRulesReport {
    fn default() -> Self {
        Self {
            allow_rules: Vec::new(),
            file_path: None,
            previous_trusted_text: None,
            diff: None,
            can_trust: false,
            trusted: true,
        }
    }
}

/// Workspace-level `.tars/workspace.toml` status observed when opening or creating a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceConfigReport {
    /// Path to `<canonical_workspace_root>/.tars/workspace.toml`, when a workspace is configured.
    pub file_path: Option<std::path::PathBuf>,
    /// Selected `default_profile` name declared in `workspace.toml`, if any.
    pub default_profile: Option<String>,
    /// Previously trusted raw text from SQLite when the file changed.
    pub previous_trusted_text: Option<String>,
    /// Line-by-line diff between `previous_trusted_text` and the current file text, when changed.
    pub diff: Option<String>,
    /// Whether this session has a Store that can persist workspace config trust.
    pub can_trust: bool,
    /// Whether `.tars/workspace.toml` itself is content-pinned and unmodified (also `true` when absent).
    pub trusted: bool,
    /// Whether the DB exists at schema `< 10` so `workspace_config` trust cannot yet be read.
    pub schema_v9_unavailable: bool,
    /// Parse or safety error reason when `.tars/workspace.toml` could not be loaded.
    pub error_reason: Option<String>,
    /// Whether `default_profile` targets a workspace `.tars/agents/<name>.md` requiring `workspace_agents` trust too.
    pub requires_workspace_agents_trust: bool,
    /// Whether the dual trust gate is satisfied (`trusted` and, if required, `workspace_agents` trusted).
    pub active: bool,
}

impl Default for WorkspaceConfigReport {
    fn default() -> Self {
        Self {
            file_path: None,
            default_profile: None,
            previous_trusted_text: None,
            diff: None,
            can_trust: false,
            trusted: true,
            schema_v9_unavailable: false,
            error_reason: None,
            requires_workspace_agents_trust: false,
            active: false,
        }
    }
}

/// Facts learned while an instance was opened, for optional caller reporting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenReport {
    /// A saved `full-access` mode was replaced by `ask` because the frozen
    /// definition was not created with `full-access`.
    pub permission_downgraded: bool,
    /// Trust and activation status of workspace command permission rules.
    pub workspace_rules: WorkspaceRulesReport,
    /// Trust and activation status of workspace `.tars/agents/*.md` presets.
    pub workspace_agents: WorkspaceAgentsReport,
    /// Trust and activation status of workspace `.tars/mcp.json`.
    pub workspace_mcp: tars_extensions::mcp::WorkspaceMcpReport,
    /// Trust and activation status of workspace `.tars/workspace.toml`.
    pub workspace_config: WorkspaceConfigReport,
}

/// Running compaction settings for one open session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionSettings {
    /// Whether automatic compaction is enabled.
    pub auto_compact: bool,
    /// Trigger percentage of the context window.
    pub compact_threshold: u8,
    /// Frozen model context window, or none when unknown.
    pub context_window: Option<u64>,
}

/// Retained-work capacity of one open session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkCapacity {
    /// Records currently retained, including terminal and unread ones.
    pub used: usize,
    /// Configured maximum; zero rejects new work.
    pub capacity: usize,
}

/// Current conservative request-size estimate and configured window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextUsage {
    /// Estimated prompt size of the next request, in tokens.
    pub estimate_tokens: u64,
    /// Frozen model context window, or none when unknown.
    pub context_window: Option<u64>,
    /// Whether automatic compaction is enabled.
    pub auto_compact: bool,
    /// Trigger percentage of the context window.
    pub compact_threshold: u8,
}

/// Read-only lookup and managed status; does not grant mutable owner access.
#[derive(Clone, Debug)]
pub struct SessionStatus {
    /// Exact active instance.
    pub target: SessionTarget,
    /// Opening, open, closing or failure state.
    pub lifecycle: Lifecycle,
    /// Last persistence progress or outcome.
    pub save: SaveStatus,
    /// Work awaiting execution completion or its associated save.
    pub active_work: Option<WorkRef>,
    /// Lifecycle failure, if any; work results remain independently observable.
    pub error: Option<ApplicationError>,
}

/// Explicit close policy; in-flight close policies cannot silently change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosePolicy {
    /// Confirm the latest actual materials before releasing the writer.
    Save,
    /// Abandon local unsaved materials after running work and I/O have stopped.
    DiscardLocal,
}
