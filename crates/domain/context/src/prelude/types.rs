use super::contract::DynamicSection;
use causa::kernel::ContextBlock;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use tars_catalog::agents::{AgentDiagnostic, AgentDiagnosticKind, AgentRegistry};
use tars_catalog::skills::{SkillDiagnostic, SkillDiagnosticKind, SkillRegistry};
pub use tars_kernel::definition::{DynamicCustomSlot, PreludeDefinition, StaticCustomSlot};
use tars_kernel::definition::{SessionDefinition, WorkspaceTool};
use tars_kernel::policy::PermissionMode;

/// Active built-in capability categories advertised inside `tars:prelude:env`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CapabilityCategory {
    /// Workspace read/list/search/find tools (`list_directory`, `read_file`, `search_text`, `find_files`).
    WorkspaceRead,
    /// Workspace write/edit tools (`write_file`, `edit_file`).
    WorkspaceWrite,
    /// Sandboxed command execution (`run_command`).
    Command,
    /// History and artifact inspection (`recall`).
    Recall,
    /// On-demand skill loading (`load_skill`).
    Skills,
    /// Configured MCP server tools.
    Mcp,
}

impl CapabilityCategory {
    /// Stable lowercase identifier rendered in `<env>`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceRead => "workspace_read",
            Self::WorkspaceWrite => "workspace_write",
            Self::Command => "command",
            Self::Recall => "recall",
            Self::Skills => "skills",
            Self::Mcp => "mcp",
        }
    }
}

/// Maximum number of discovered subdirectory instruction paths retained per session.
pub const MAX_DISCOVERED_INSTRUCTION_DIRS: usize = 16;

/// Mutable runtime facts evaluated when building or refreshing the dynamic prelude.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreludeRuntimeState {
    /// Canonicalized workspace root, if configured.
    pub workspace_root: Option<PathBuf>,
    /// Active permission mode for the current turn.
    pub permission_mode: PermissionMode,
    /// Active built-in capability categories (sorted deterministically).
    pub capabilities: BTreeSet<CapabilityCategory>,
    /// Host OS platform name (defaults to `std::env::consts::OS`).
    pub platform: Cow<'static, str>,
    /// Relative ancestor subdirectories within `workspace_root` whose `AGENTS.md`
    /// or `CLAUDE.md` files were discovered during prior tool calls (capped at 16).
    pub discovered_instruction_dirs: BTreeSet<PathBuf>,
}

impl PreludeRuntimeState {
    /// Constructs runtime state from a [`SessionDefinition`], current mode, and persistence flag.
    pub fn from_definition(
        definition: &SessionDefinition,
        permission_mode: PermissionMode,
        persistent: bool,
    ) -> Self {
        let mut capabilities = BTreeSet::new();
        for tool in &definition.tools {
            match tool {
                WorkspaceTool::ListDirectory
                | WorkspaceTool::ReadFile
                | WorkspaceTool::SearchText
                | WorkspaceTool::FindFiles => {
                    capabilities.insert(CapabilityCategory::WorkspaceRead);
                }
                WorkspaceTool::WriteFile | WorkspaceTool::EditFile => {
                    capabilities.insert(CapabilityCategory::WorkspaceWrite);
                }
                WorkspaceTool::RunCommand => {
                    capabilities.insert(CapabilityCategory::Command);
                }
            }
        }
        if persistent {
            capabilities.insert(CapabilityCategory::Recall);
        }
        if !definition.mcp_servers.is_empty() {
            capabilities.insert(CapabilityCategory::Mcp);
        }
        Self {
            workspace_root: definition.workspace_root.clone(),
            permission_mode,
            capabilities,
            platform: Cow::Borrowed(std::env::consts::OS),
            discovered_instruction_dirs: BTreeSet::new(),
        }
    }
}

/// Budget inputs controlling default cap and small-window tightening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreludeBudgetConfig {
    /// Model context window in tokens, or `None` when unknown.
    pub context_window: Option<u64>,
    /// Compaction trigger percentage (`10..=95`, default `70`).
    pub compact_threshold: u8,
    /// Estimated tokens occupied by the folded tool declarations.
    pub folded_tool_declaration_estimate: u64,
}

impl Default for PreludeBudgetConfig {
    fn default() -> Self {
        Self {
            context_window: None,
            compact_threshold: 70,
            folded_tool_declaration_estimate: 0,
        }
    }
}

/// Category of non-fatal warning produced while refreshing dynamic prelude state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreludeDiagnosticKind {
    /// Reading a dynamic file encountered a temporary I/O error.
    IoError,
    /// A dynamic file contained invalid UTF-8 bytes.
    InvalidUtf8,
    /// A dynamic file exceeded the maximum read size.
    TooLarge,
    /// A configured dynamic file path did not point to a regular file.
    NotAFile,
    /// A non-fatal skill discovery warning.
    Skill(SkillDiagnosticKind),
    /// A non-fatal agent discovery warning.
    Agent(AgentDiagnosticKind),
}

/// Structured warning emitted during prelude assembly or runtime refresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreludeDiagnostic {
    /// Affected dynamic section, if applicable.
    pub section: Option<DynamicSection>,
    /// Filesystem path associated with the warning.
    pub path: PathBuf,
    /// Categorized diagnostic kind.
    pub kind: PreludeDiagnosticKind,
    /// Human-readable description of the warning.
    pub message: String,
}

impl From<SkillDiagnostic> for PreludeDiagnostic {
    fn from(diag: SkillDiagnostic) -> Self {
        Self {
            section: Some(DynamicSection::Skills),
            path: diag.path,
            kind: PreludeDiagnosticKind::Skill(diag.kind),
            message: diag.message,
        }
    }
}

impl From<AgentDiagnostic> for PreludeDiagnostic {
    fn from(diag: AgentDiagnostic) -> Self {
        Self {
            section: Some(DynamicSection::Agents),
            path: diag.path,
            kind: PreludeDiagnosticKind::Agent(diag.kind),
            message: diag.message,
        }
    }
}

/// Fatal error raised in strict creation mode when an explicit or present prelude file cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum PreludeError {
    /// I/O error reading a prelude file.
    #[error("failed to read prelude file {path:?}: {kind:?}")]
    Io {
        /// File path that failed.
        path: PathBuf,
        /// I/O error category.
        kind: io::ErrorKind,
    },
    /// File is not valid UTF-8.
    #[error("prelude file {path:?} is not valid UTF-8")]
    InvalidUtf8 {
        /// File path that failed UTF-8 decoding.
        path: PathBuf,
    },
    /// File exceeds the bounded prelude read limit.
    #[error("prelude file {path:?} exceeds {limit} bytes")]
    TooLarge {
        /// File path that exceeded the limit.
        path: PathBuf,
        /// Maximum allowed bytes.
        limit: usize,
    },
    /// Path exists (or was explicitly requested) but is not a regular file.
    #[error("prelude file {path:?} is not a regular file")]
    NotAFile {
        /// Path that was not a regular file.
        path: PathBuf,
    },
}

/// Output of [`super::build_initial_prelude`].
#[derive(Clone, Debug)]
pub struct InitialPrelude {
    /// Ordered static (`Role::System`) followed by dynamic (`Role::User`) blocks.
    pub blocks: Vec<ContextBlock>,
    /// Validated skill registry discovered during initial assembly.
    pub registry: SkillRegistry,
    /// Validated agent registry discovered during initial assembly.
    pub agent_registry: AgentRegistry,
    /// Non-fatal diagnostics (e.g. skipped malformed `SKILL.md` or agent `.md` files).
    pub diagnostics: Vec<PreludeDiagnostic>,
    /// Effective byte budget applied to the prelude.
    pub effective_budget_bytes: usize,
}

/// Output of [`super::evaluate_dynamic_updates`].
#[derive(Clone, Debug)]
pub struct DynamicUpdate {
    /// Incremental `tars:prelude:update:*` `Role::User` blocks to append before the next user message.
    pub blocks: Vec<ContextBlock>,
    /// Freshly discovered skill registry for the current turn.
    pub registry: SkillRegistry,
    /// Freshly discovered agent registry for the current turn.
    pub agent_registry: AgentRegistry,
    /// Non-fatal warnings recorded during tolerant refresh.
    pub diagnostics: Vec<PreludeDiagnostic>,
    /// Whether the `<available_skills>` prelude section changed on this turn.
    pub skills_changed: bool,
    /// Whether the `<available_agents>` prelude section changed on this turn.
    pub agents_changed: bool,
}
