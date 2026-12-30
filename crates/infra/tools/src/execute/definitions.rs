//! JSON-schema tool definitions for the built-in workspace tools.

use causa::kernel::ToolDefinition;
use serde_json::json;
use tars_kernel::definition::{
    CommandSettings, WorkspaceTool, WorkspaceToolLimits, WriteToolLimits,
};
use tars_kernel::policy::{ToolPermissionClass, append_permission_mode_hint};

/// Class for the ordinary call. A command requesting sandbox escape is classified separately.
pub(super) fn workspace_permission_class(kind: WorkspaceTool) -> ToolPermissionClass {
    match kind {
        WorkspaceTool::ListDirectory
        | WorkspaceTool::ReadFile
        | WorkspaceTool::SearchText
        | WorkspaceTool::FindFiles => ToolPermissionClass::KnownReadOnly,
        WorkspaceTool::WriteFile | WorkspaceTool::EditFile => ToolPermissionClass::BuiltinWrite,
        WorkspaceTool::RunCommand => ToolPermissionClass::BuiltinCommand,
    }
}

/// Build the model-facing [`ToolDefinition`] for one built-in [`WorkspaceTool`].
pub fn workspace_tool_definition(
    kind: WorkspaceTool,
    limits: &WorkspaceToolLimits,
    write_limits: &WriteToolLimits,
    command_settings: CommandSettings,
) -> ToolDefinition {
    let (description, fields): (String, serde_json::Value) = match kind {
        WorkspaceTool::ListDirectory => (
            "List a single workspace directory (relative path or absolute path inside the workspace) without following links.".to_owned(),
            json!({"path":{"type":"string","maxLength":4096,"description":"Workspace-relative directory or absolute path inside the workspace."},"limit":{"type":"integer","minimum":1,"maximum":limits.max_directory_entries}}),
        ),
        WorkspaceTool::ReadFile => (
            "Read UTF-8 lines or view a raster image (PNG, JPEG, GIF, WebP) from a workspace file (relative path or absolute path inside the workspace; text defaults to 1000 lines, max 2000, 1-based).".to_owned(),
            json!({"path":{"type":"string","maxLength":4096,"description":"Workspace-relative file or absolute path inside the workspace."},"start_line":{"type":"integer","minimum":1},"max_lines":{"type":"integer","minimum":1,"maximum":2000}}),
        ),
        WorkspaceTool::SearchText => (
            "Search a sandboxed workspace tree with ripgrep, honoring .gitignore \
             (including nested and negated rules) and skipping .git. The query is a \
             single-line literal of at most 1024 UTF-8 bytes unless regex is true; \
             regex mode uses ripgrep's linear-time engine. Read-only; no network."
                .to_owned(),
            json!({
                "path": {"type":"string","maxLength":4096,"description":"Workspace directory or regular file (relative or absolute path inside the workspace); '.' is the workspace root."},
                "query": {"type":"string","minLength":1,"maxLength":1024},
                "max_matches": {"type":"integer","minimum":1,"maximum":limits.max_search_matches},
                "regex": {"type":"boolean","description":"Treat the query as a regular expression instead of a literal."},
                "ignore_case": {"type":"boolean","description":"Match case-insensitively; the default is case-sensitive."},
                "glob": {"type":"string","minLength":1,"maxLength":256,"description":"One inclusive glob filter passed to ripgrep, for example *.rs."},
                "context_lines": {"type":"integer","minimum":0,"maximum":3,"description":"Context lines included before and after each match."},
                "include_ignored": {"type":"boolean","description":"Also search ignored files; .git, .hg, .svn and .jj stay excluded."}
            }),
        ),
        WorkspaceTool::FindFiles => (
            "Find regular files under a workspace directory (relative or absolute path inside the workspace) matching an optional glob \
             pattern, honoring .gitignore and .ignore rules and skipping version-control \
             metadata (.git, .hg, .svn, .jj). Returns workspace-relative paths sorted \
             deterministically (BFS by depth, then lexicographically). Read-only; never follows \
             symbolic links."
                .to_owned(),
            json!({
                "path": {"type":"string","maxLength":4096,"description":"Workspace directory (relative or absolute path inside the workspace); defaults to '.' (workspace root)."},
                "pattern": {"type":"string","minLength":1,"maxLength":256,"description":"Optional glob pattern (for example '*.rs' or 'src/**/*.rs'). Without '/', matches basename; with '/', matches relative to 'path'. If omitted, matches all regular files."},
                "max_results": {"type":"integer","minimum":1,"maximum":limits.max_search_matches},
                "max_depth": {"type":"integer","minimum":1,"maximum":limits.max_search_depth,"description":"Maximum directory depth from 'path' (depth 1 = immediate children)."},
                "ignore_case": {"type":"boolean","description":"Match pattern case-insensitively (default false)."},
                "include_ignored": {"type":"boolean","description":"Also include files matched by .gitignore/.ignore; .git, .hg, .svn and .jj stay excluded."}
            }),
        ),
        WorkspaceTool::WriteFile => (
            "Write full UTF-8 content to a workspace file (relative path or absolute path inside the workspace), creating missing directories or overwriting atomically. Overwriting an existing file requires calling read_file first (and re-reading if modified externally, e.g. by run_command); new files can be created directly."
                .to_owned(),
            json!({"path":{"type":"string","maxLength":4096,"description":"Workspace-relative file or absolute path inside the workspace."},"content":{"type":"string"}}),
        ),
        WorkspaceTool::EditFile => (
            "Replace exact text segments in a workspace file (relative path or absolute path inside the workspace); all edits apply simultaneously against the original content. Requires reading the latest version with read_file first (re-read if modified externally, e.g. by run_command)."
                .to_owned(),
            json!({
                "path": {"type":"string","maxLength":4096,"description":"Workspace-relative file or absolute path inside the workspace."},
                "edits": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": write_limits.max_edit_segments,
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_text": {"type": "string"},
                            "new_text": {"type": "string"}
                        },
                        "required": ["old_text", "new_text"],
                        "additionalProperties": false
                    }
                }
            }),
        ),
        WorkspaceTool::RunCommand => (
            format!(
                "Run one shell command in a sandboxed workspace (default timeout {}s, max {}s; pass timeout_secs for slower builds/tests); network is disabled unless the session enables it. Writes outside workspace (e.g. /tmp; use workspace or $TMPDIR) fail unless outside_sandbox=true with justification.",
                command_settings.default_timeout_secs,
                command_settings.max_timeout_secs,
            ),
            json!({
                "command": {"type":"string","minLength":1,"maxLength":16384},
                "workdir": {"type":"string","maxLength":4096,"description":"Working directory (relative path or absolute path inside the workspace)."},
                "timeout_secs": {"type":"integer","minimum":1,"maximum":command_settings.max_timeout_secs,"description":format!("Per-command timeout in seconds (default {}s, max {}s).", command_settings.default_timeout_secs, command_settings.max_timeout_secs)},
                "outside_sandbox": {"type":"boolean","description":"Run this one command outside the sandbox; requires justification."},
                "justification": {"type":"string","maxLength":1024,"description":"Why outside execution is needed; at most 1 KiB (UTF-8 bytes)."},
                "background": {"type":"boolean","description":"Run this command in the background and return immediately with a command_id; inspect or stop it with read_command_output and stop_command."}
            }),
        ),
    };
    let required = match kind {
        WorkspaceTool::SearchText => json!(["path", "query"]),
        WorkspaceTool::FindFiles => json!([]),
        WorkspaceTool::WriteFile => json!(["path", "content"]),
        WorkspaceTool::EditFile => json!(["path", "edits"]),
        WorkspaceTool::RunCommand => json!(["command"]),
        _ => json!(["path"]),
    };
    let description = append_permission_mode_hint(&description, workspace_permission_class(kind));
    ToolDefinition::new(
        kind.name(),
        description,
        json!({"type":"object","properties":fields,"required":required,"additionalProperties":false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_tool_definitions_include_static_minimum_permission_mode_hints() {
        let limits = WorkspaceToolLimits::default();
        let write_limits = WriteToolLimits::default();
        let command_settings = CommandSettings::default();

        for tool in WorkspaceTool::ALL {
            let def = workspace_tool_definition(tool, &limits, &write_limits, command_settings);
            if tool.is_readonly() {
                assert!(
                    def.description
                        .ends_with("Minimum permission mode: read-only."),
                    "{} should advertise read-only floor: {}",
                    tool.name(),
                    def.description
                );
            } else {
                assert!(
                    def.description
                        .ends_with("Minimum permission mode: ask (blocked in read-only)."),
                    "{} should advertise ask floor: {}",
                    tool.name(),
                    def.description
                );
            }
        }
    }
}
