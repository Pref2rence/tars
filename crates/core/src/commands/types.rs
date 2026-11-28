use std::collections::BTreeMap;
use std::path::PathBuf;

/// Origin scope of a discovered custom slash command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandScope {
    /// User-level command from `<config_dir>/commands/`.
    User,
    /// Workspace-level command from `<workspace_root>/.tars/commands/`.
    Workspace,
}

/// Validated Markdown custom slash command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomCommand {
    /// Normalized command name (`<name>` or `<ns>:<name>`).
    pub name: String,
    /// Optional concise description parsed from YAML frontmatter.
    pub description: Option<String>,
    /// Optional argument hint parsed from YAML frontmatter (`argument-hint`).
    pub argument_hint: Option<String>,
    /// Scope from which the command was loaded.
    pub scope: CommandScope,
    /// Canonical path to the source `.md` file.
    pub source_path: PathBuf,
    /// Prompt template body with frontmatter stripped.
    pub body: String,
}

/// Category of non-fatal warning recorded during custom command discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandDiagnosticKind {
    /// A commands root directory could not be opened or inspected.
    DirectoryUnavailable,
    /// A command file or namespace used an invalid name or unsupported nesting depth.
    InvalidName,
    /// A command file had malformed YAML frontmatter.
    InvalidFrontmatter,
    /// A symlink resolved outside its commands root directory.
    SymlinkEscape,
    /// Reading a command entry or file failed due to I/O or non-regular file type.
    IoError,
    /// A command file did not contain valid UTF-8.
    InvalidUtf8,
    /// A command file exceeded [`crate::commands::MAX_COMMAND_FILE_BYTES`].
    TooLarge,
    /// Discovery reached [`crate::commands::MAX_CUSTOM_COMMANDS`] and truncated remaining entries.
    LimitExceeded,
}

/// Non-fatal diagnostic emitted when a custom command entry or directory is skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandDiagnostic {
    /// Path associated with the diagnostic.
    pub path: PathBuf,
    /// Categorized reason the entry or directory was skipped.
    pub kind: CommandDiagnosticKind,
    /// Human-readable explanation of the failure.
    pub message: String,
}

/// Result of scanning user and (trusted) workspace custom command directories.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandDiscovery {
    /// Discovered commands keyed by normalized command name, ordered lexicographically.
    pub commands: BTreeMap<String, CustomCommand>,
    /// Non-fatal diagnostics for skipped files or directories.
    pub diagnostics: Vec<CommandDiagnostic>,
}
