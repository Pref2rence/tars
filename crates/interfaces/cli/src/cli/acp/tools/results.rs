//! Live-only projections of committed root calls. Never resolve artifacts or
//! re-read a file from disk to reconstruct an earlier write.
use super::{BlockId, HashMap, Path, Result, ToolProgress, ToolResultStatus, Updates, WorkRef, s};
use causa::kernel::{BlockContent, ToolCallPayload, ToolResultPayload};
use serde_json::Value;
use tars_app::application::ManagedSession;

pub(super) const MAX_BYTES: usize = 16 * 1024;

fn visible(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_directory"
            | "search_text"
            | "find_files"
            | "write_file"
            | "edit_file"
            | "run_command"
            | "run_code"
            | "web_search"
            | "tool_search"
    ) || name.starts_with("mcp_")
}

impl Updates {
    pub(in crate::cli::acp) fn results(
        &self,
        session: &ManagedSession,
        root: &Path,
        observed: &HashMap<BlockId, (&WorkRef, ToolProgress)>,
    ) -> Result<()> {
        if !observed.values().any(|(_, call)| visible(&call.tool_name)) {
            return Ok(());
        }
        let Ok(materials) = session.read_materials() else {
            return Ok(());
        };
        let mut declarations = HashMap::new();
        for block in materials.context.blocks() {
            match block.content() {
                BlockContent::ToolCall(call) if observed.contains_key(&block.id()) => {
                    declarations.insert(block.id(), call);
                }
                BlockContent::ToolResult(result) => {
                    let key = result.call_block_id;
                    let Some(call) = declarations.remove(&key) else {
                        continue;
                    };
                    let (work, progress) = &observed[&key];
                    if !visible(&call.tool_name) || call.tool_name != progress.tool_name {
                        continue;
                    }
                    let Some((id, _)) = self.calls.get(&(work.turn_id.0.clone(), key)) else {
                        continue;
                    };
                    let fields = project(call, result, progress, root, self.previews.get(id));
                    self.send(s::SessionUpdate::ToolCallUpdate(s::ToolCallUpdate::new(
                        id.clone(),
                        fields,
                    )))?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn project(
    call: &ToolCallPayload,
    result: &ToolResultPayload,
    progress: &ToolProgress,
    root: &Path,
    preview: Option<&String>,
) -> s::ToolCallUpdateFields {
    let mut fields = s::ToolCallUpdateFields::new();
    // The reporter can produce valid JSON even for an abbreviated object.
    if let Ok(input) = serde_json::from_str::<Value>(&progress.arguments_summary)
        && input.is_object()
        && input == call.arguments
    {
        fields = fields.raw_input(input);
    }
    let output = &result.output.content;
    let encoded = output.to_string();
    let mut content = Vec::new();
    if !result.output.is_truncated()
        && result.output.artifact.is_none()
        && encoded.len() <= MAX_BYTES
    {
        fields = fields.raw_output(output.clone());
        let text = output.as_str().unwrap_or(&encoded);
        content.push(s::ToolCallContent::Content(s::Content::new(
            text.to_owned(),
        )));
    } else {
        content.push(s::ToolCallContent::Content(s::Content::new(
            "Tool output shortened or too large to display.",
        )));
    }
    if result.status == ToolResultStatus::Succeeded
        && matches!(call.tool_name.as_str(), "write_file" | "edit_file")
        && let Some(path) = output.get("path").and_then(Value::as_str)
        && Path::new(path).components().all(|p| {
            matches!(
                p,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        let path = root.join(path);
        fields = fields.locations(vec![s::ToolCallLocation::new(path.clone())]);
        if call.tool_name == "write_file"
            && output["action"] == "created"
            && let Some(text) = call.arguments.get("content").and_then(Value::as_str)
            && text.len() <= MAX_BYTES
            && output["bytes_written"] == text.len()
        {
            content.push(s::ToolCallContent::Diff(s::Diff::new(path, text)));
        } else if let Some(diff) = preview {
            content.push(s::ToolCallContent::Content(s::Content::new(diff.clone())));
        }
    }
    fields.content(content)
}
