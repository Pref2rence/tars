use super::state::ROLE_PROMPT_SOURCE;
use super::types::*;
use causa::kernel::{BlockContent, BlockMeta, Context, ContextBlock, ControlError, Role};
use causa::runtime::{TurnInterruption, TurnResult, new_block_id};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tars_execution::events::{AgentInteraction, OnParentComplete, OperationStatus};
use tars_execution::session::WorkResult;
use tars_kernel::definition::{ChildNarrowingRequest, SessionDefinition, permission_mode_rank};
use tars_kernel::policy::PermissionMode;
use tars_store_sqlite::StoreError;

#[derive(Serialize)]
pub(super) struct OperationOutcomeJson {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

#[derive(Serialize)]
struct CanonicalSpawnFingerprint<'a> {
    kind: &'static str,
    caller_agent_id: &'a str,
    name: &'a str,
    preset_name: Option<&'a str>,
    role_prompt: Option<&'a str>,
    prompt: &'a str,
    narrowing: CanonicalNarrowing<'a>,
    interaction: AgentInteraction,
    execution_mode: &'static str,
    on_parent_complete: OnParentComplete,
    timeout_secs: Option<u64>,
    max_rounds: Option<u32>,
    coalesce_key: Option<&'a str>,
}

#[derive(Serialize)]
struct CanonicalNarrowing<'a> {
    model_override: Option<CanonicalModelOverride<'a>>,
    workspace_root: Option<Option<String>>,
    tools: Option<&'a [tars_kernel::definition::WorkspaceTool]>,
    tool_limits: Option<&'a tars_kernel::definition::WorkspaceToolLimits>,
    write_limits: Option<Option<tars_kernel::definition::WriteToolLimits>>,
    command: Option<Option<tars_kernel::definition::CommandSettings>>,
    code_execution: Option<Option<tars_kernel::definition::CodeExecutionSettings>>,
    mcp_server_ids: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_search: Option<&'a tars_kernel::definition::ToolSearchOverrides>,
    max_model_rounds: Option<u32>,
    max_tool_calls: Option<u32>,
    work_timeout_secs: Option<u64>,
    permission_mode: Option<PermissionMode>,
}

#[derive(Serialize)]
struct CanonicalModelOverride<'a> {
    provider: Option<tars_kernel::definition::Provider>,
    model: Option<&'a str>,
    endpoint: Option<Option<&'a str>>,
    credential: Option<&'a tars_kernel::definition::CredentialRef>,
    max_output_tokens: Option<Option<u32>>,
    reasoning_effort: Option<Option<&'a str>>,
    enabled_reasoning_efforts: Option<Option<&'a [String]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_modalities: Option<Option<&'a [String]>>,
    temperature: Option<Option<tars_kernel::definition::Temperature>>,
    #[serde(serialize_with = "sorted_json")]
    extra_body: Option<&'a serde_json::Map<String, serde_json::Value>>,
    #[serde(serialize_with = "sorted_json")]
    extra_tools: Option<&'a [serde_json::Value]>,
    web_search: Option<Option<bool>>,
    context_window: Option<Option<u64>>,
    max_model_attempts: Option<Option<u32>>,
    #[serde(serialize_with = "sorted_json")]
    render_options: Option<&'a serde_json::Map<String, serde_json::Value>>,
}

// Fingerprints predate serde_json/preserve_order. Sort only free-form JSON,
// keeping both the surrounding struct field order and array order intact.
fn sorted_json<T: Serialize, S: serde::Serializer>(
    value: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut json = serde_json::to_value(value).map_err(serde::ser::Error::custom)?;
    json.sort_all_objects();
    json.serialize(serializer)
}

#[derive(Serialize)]
struct CanonicalMessageFingerprint<'a> {
    kind: &'static str,
    caller_agent_id: &'a str,
    target_agent_id: &'a str,
    prompt: &'a str,
    execution_mode: &'static str,
    on_parent_complete: OnParentComplete,
    timeout_secs: Option<u64>,
    max_rounds: Option<u32>,
    coalesce_key: Option<&'a str>,
}

pub(super) fn work_result_to_terminal_status(
    result: &WorkResult,
    timed_out: bool,
) -> OperationStatus {
    match (result, timed_out) {
        (WorkResult::Run(TurnResult::Completed { .. }), _) => OperationStatus::Completed,
        (
            WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::DeadlineExceeded { .. },
            })
            | WorkResult::StoppedBeforeRun(ControlError::TimedOut),
            _,
        ) => OperationStatus::Deadline,
        (
            WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::Cancelled { .. },
            })
            | WorkResult::StoppedBeforeRun(ControlError::Cancelled),
            true,
        ) => OperationStatus::Deadline,
        (
            WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::Cancelled { .. },
            })
            | WorkResult::StoppedBeforeRun(ControlError::Cancelled),
            false,
        ) => OperationStatus::Cancelled,
        (WorkResult::Run(TurnResult::Interrupted { .. }), _)
        | (WorkResult::AssemblyFailed(_), _) => OperationStatus::Failed,
        (WorkResult::Faulted(_), _) => OperationStatus::Faulted,
    }
}

fn clean_lexical_absolute(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return None,
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                cleaned.push(component.as_os_str());
            }
        }
    }
    Some(cleaned)
}

pub(super) fn verify_capability_coverage(
    caller: &SessionDefinition,
    caller_live_mode: PermissionMode,
    target: &SessionDefinition,
    target_live_mode: PermissionMode,
    requested_timeout_secs: Option<u64>,
    requested_max_rounds: Option<u32>,
) -> Result<(), CoordinatorError> {
    // 1. Workspace root
    if let Some(target_ws) = &target.workspace_root {
        let Some(caller_ws) = &caller.workspace_root else {
            return Err(CoordinatorError::CapabilityMismatch(
                "target requires workspace_root absent from caller".into(),
            ));
        };
        let (Some(cw), Some(tw)) = (
            clean_lexical_absolute(caller_ws),
            clean_lexical_absolute(target_ws),
        ) else {
            return Err(CoordinatorError::CapabilityMismatch(
                "invalid workspace_root".into(),
            ));
        };
        if !tw.starts_with(&cw) {
            return Err(CoordinatorError::CapabilityMismatch(
                "target workspace_root exceeds caller workspace_root".into(),
            ));
        }
    }

    // 2. Tools subset
    for tool in &target.tools {
        if !caller.tools.contains(tool) {
            return Err(CoordinatorError::CapabilityMismatch(format!(
                "target enables tool '{}' absent from caller",
                tool.name()
            )));
        }
    }

    // 3. Tool limits
    let tl = &target.tool_limits;
    let cl = &caller.tool_limits;
    if tl.max_concurrent_operations > cl.max_concurrent_operations
        || tl.call_timeout_secs > cl.call_timeout_secs
        || tl.max_output_bytes > cl.max_output_bytes
        || tl.max_directory_entries > cl.max_directory_entries
        || tl.max_file_scan_bytes > cl.max_file_scan_bytes
        || tl.max_search_files > cl.max_search_files
        || tl.max_search_depth > cl.max_search_depth
        || tl.max_search_scan_bytes > cl.max_search_scan_bytes
        || tl.max_search_matches > cl.max_search_matches
    {
        return Err(CoordinatorError::CapabilityMismatch(
            "target tool_limits exceed caller bounds".into(),
        ));
    }

    // 4. Write limits
    let target_has_write = target.tools.iter().any(|t| {
        matches!(
            t,
            tars_kernel::definition::WorkspaceTool::WriteFile
                | tars_kernel::definition::WorkspaceTool::EditFile
        )
    });
    let caller_has_write = caller.tools.iter().any(|t| {
        matches!(
            t,
            tars_kernel::definition::WorkspaceTool::WriteFile
                | tars_kernel::definition::WorkspaceTool::EditFile
        )
    });
    if target_has_write || target.write_limits.is_some() {
        let caller_wl = caller
            .write_limits
            .or_else(|| caller_has_write.then(tars_kernel::definition::WriteToolLimits::default))
            .ok_or_else(|| {
                CoordinatorError::CapabilityMismatch("target write_limits exceed caller".into())
            })?;
        let target_wl = target.write_limits.unwrap_or_default();
        if target_wl.max_edit_file_bytes > caller_wl.max_edit_file_bytes
            || target_wl.max_write_bytes > caller_wl.max_write_bytes
            || target_wl.max_edit_segments > caller_wl.max_edit_segments
        {
            return Err(CoordinatorError::CapabilityMismatch(
                "target write_limits exceed caller bounds".into(),
            ));
        }
    }

    // 5. Command settings
    if let Some(target_cmd) = target.effective_command_settings() {
        let Some(caller_cmd) = caller.effective_command_settings() else {
            return Err(CoordinatorError::CapabilityMismatch(
                "target command settings absent from caller".into(),
            ));
        };
        if (caller_cmd.network == tars_kernel::definition::CommandNetwork::None
            && target_cmd.network == tars_kernel::definition::CommandNetwork::Open)
            || target_cmd.default_timeout_secs > caller_cmd.default_timeout_secs
            || target_cmd.max_timeout_secs > caller_cmd.max_timeout_secs
        {
            return Err(CoordinatorError::CapabilityMismatch(
                "target command settings exceed caller bounds".into(),
            ));
        }
    }

    // 6. Code execution
    if let Some(tce) = target.code_execution {
        if let Some(cce) = caller.code_execution {
            if tce.timeout_secs > cce.timeout_secs
                || tce.memory_limit_bytes > cce.memory_limit_bytes
                || tce.stack_limit_bytes > cce.stack_limit_bytes
                || tce.max_subcalls > cce.max_subcalls
                || tce.max_concurrency > cce.max_concurrency
                || tce.max_output_bytes > cce.max_output_bytes
            {
                return Err(CoordinatorError::CapabilityMismatch(
                    "target code_execution exceeds caller bounds".into(),
                ));
            }
        } else {
            let target_is_strictly_readonly = target.initial_permission_mode()
                == tars_governance::PermissionMode::ReadOnly
                && target.command.is_none()
                && target.write_limits.is_none()
                && target.tools.iter().all(|t| t.is_readonly());
            if !target_is_strictly_readonly
                || tce != tars_kernel::definition::CodeExecutionSettings::default()
            {
                return Err(CoordinatorError::CapabilityMismatch(
                    "target code_execution absent from caller".into(),
                ));
            }
        }
    }

    // 7. MCP servers subset
    for server in &target.mcp_servers {
        if !caller.mcp_servers.iter().any(|s| s == server) {
            return Err(CoordinatorError::CapabilityMismatch(format!(
                "target MCP server '{}' not covered by caller",
                server.id
            )));
        }
    }

    // 8. Permission mode
    if permission_mode_rank(target.initial_permission_mode())
        > permission_mode_rank(caller.initial_permission_mode())
        || permission_mode_rank(target_live_mode) > permission_mode_rank(caller_live_mode)
    {
        return Err(CoordinatorError::CapabilityMismatch(
            "target permission mode exceeds caller permission mode".into(),
        ));
    }

    // 9. Rounds, tool calls, and timeouts
    if tars_kernel::definition::limit_exceeds(target.max_model_rounds, caller.max_model_rounds) {
        return Err(CoordinatorError::CapabilityMismatch(
            "target max_model_rounds exceeds caller".into(),
        ));
    }
    if let Some(req_rounds) = requested_max_rounds
        && (tars_kernel::definition::limit_exceeds(Some(req_rounds), caller.max_model_rounds)
            || tars_kernel::definition::limit_exceeds(Some(req_rounds), target.max_model_rounds))
    {
        return Err(CoordinatorError::CapabilityMismatch(
            "requested max_rounds exceeds caller or target ceiling".into(),
        ));
    }
    if tars_kernel::definition::limit_exceeds(target.max_tool_calls, caller.max_tool_calls) {
        return Err(CoordinatorError::CapabilityMismatch(
            "target max_tool_calls exceeds caller".into(),
        ));
    }
    if let Some(caller_timeout) = caller.work_timeout_secs {
        if target
            .work_timeout_secs
            .is_some_and(|tt| tt > caller_timeout)
        {
            return Err(CoordinatorError::CapabilityMismatch(
                "target work_timeout_secs exceeds caller".into(),
            ));
        }
        if requested_timeout_secs.is_some_and(|rt| rt > caller_timeout) {
            return Err(CoordinatorError::CapabilityMismatch(
                "requested timeout_secs exceeds caller".into(),
            ));
        }
    }
    if let Some(target_timeout) = target.work_timeout_secs
        && requested_timeout_secs.is_some_and(|rt| rt > target_timeout)
    {
        return Err(CoordinatorError::CapabilityMismatch(
            "requested timeout_secs exceeds target work_timeout_secs".into(),
        ));
    }

    Ok(())
}

pub(super) fn build_initial_child_context(role_prompt: Option<&str>) -> Context {
    let Some(role) = role_prompt.filter(|r| !r.is_empty()) else {
        return Context::new();
    };
    Context::from_blocks(vec![ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::System, role),
        BlockMeta::from_source(ROLE_PROMPT_SOURCE),
    )])
    .expect("single fresh role prompt block has unique id")
}

pub(super) fn extract_role_prompt(context: &Context) -> Option<String> {
    context.blocks().iter().find_map(|block| {
        if block.meta().source.as_deref() == Some(ROLE_PROMPT_SOURCE)
            && let BlockContent::Message {
                role: Role::System,
                parts,
            } = block.content()
        {
            let mut text = String::new();
            for part in parts {
                if let causa::kernel::ContentPart::Text(payload) = part {
                    text.push_str(&payload.0);
                }
            }
            return Some(text);
        }
        None
    })
}

pub(super) fn extract_turn_assistant_text(context: &Context, start_block_len: usize) -> String {
    let mut chunks = Vec::new();
    for block in context.blocks().iter().skip(start_block_len) {
        if let BlockContent::Message {
            role: Role::Assistant,
            parts,
        } = block.content()
        {
            let mut msg = String::new();
            for part in parts {
                if let causa::kernel::ContentPart::Text(payload) = part {
                    msg.push_str(&payload.0);
                }
            }
            if !msg.is_empty() {
                chunks.push(msg);
            }
        }
    }
    chunks.join("\n")
}

pub(super) fn parse_error_from_outcome_json(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    val.get("error").and_then(|v| v.as_str()).map(str::to_owned)
}

pub(super) fn parse_spawn_mcp_inherited(input_json: &str) -> Option<(Option<String>, bool)> {
    // Skip ordinary messages without decoding their prompt. Unicode escapes
    // can spell the discriminator, so let serde handle those conservatively.
    if !input_json.contains("spawn_agent") && !input_json.contains(r"\u") {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(input_json).ok()?;
    if val.get("kind").and_then(|v| v.as_str()) != Some("spawn_agent") {
        return None;
    }
    let caller = val
        .get("caller_agent_id")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let inherited = val
        .get("narrowing")
        .and_then(|n| n.get("mcp_server_ids"))
        .is_some_and(serde_json::Value::is_null);
    Some((caller, inherited))
}

fn canonical_narrowing_view(req: &ChildNarrowingRequest) -> CanonicalNarrowing<'_> {
    CanonicalNarrowing {
        model_override: req.model_override.as_ref().map(|m| CanonicalModelOverride {
            provider: m.provider,
            model: m.model.as_deref(),
            endpoint: m.endpoint.as_ref().map(|e| e.as_deref()),
            credential: m.credential.as_ref(),
            max_output_tokens: m.max_output_tokens,
            reasoning_effort: m.reasoning_effort.as_ref().map(|r| r.as_deref()),
            enabled_reasoning_efforts: m
                .enabled_reasoning_efforts
                .as_ref()
                .map(|efforts| efforts.as_deref()),
            input_modalities: m
                .input_modalities
                .as_ref()
                .map(|modalities| modalities.as_deref()),
            temperature: m.temperature,
            extra_body: m.extra_body.as_ref(),
            extra_tools: m.extra_tools.as_deref(),
            web_search: m.web_search,
            context_window: m.context_window,
            max_model_attempts: m.max_model_attempts,
            render_options: m.render_options.as_ref(),
        }),
        workspace_root: req
            .workspace_root
            .as_ref()
            .map(|opt| opt.as_ref().map(|p| p.to_string_lossy().into_owned())),
        tools: req.tools.as_deref(),
        tool_limits: req.tool_limits.as_ref(),
        write_limits: req.write_limits,
        command: req.command,
        code_execution: req.code_execution,
        mcp_server_ids: req.mcp_server_ids.as_deref(),
        tool_search: req.tool_search.as_ref(),
        max_model_rounds: req.max_model_rounds,
        max_tool_calls: req.max_tool_calls,
        work_timeout_secs: req.work_timeout_secs,
        permission_mode: req.permission_mode,
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub(super) fn serialize_spawn_input(req: &SpawnAgentRequest) -> Result<String, CoordinatorError> {
    let payload = CanonicalSpawnFingerprint {
        kind: "spawn_agent",
        caller_agent_id: &req.caller_agent_id,
        name: &req.name,
        preset_name: req.preset_name.as_deref(),
        role_prompt: req.role_prompt.as_deref(),
        prompt: &req.prompt,
        narrowing: canonical_narrowing_view(&req.narrowing),
        interaction: req.interaction,
        execution_mode: "background",
        on_parent_complete: req.on_parent_complete,
        timeout_secs: req.timeout_secs,
        max_rounds: req.max_rounds,
        coalesce_key: req.coalesce_key.as_deref(),
    };
    serde_json::to_string(&payload)
        .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))
}

pub(super) fn serialize_message_input(
    req: &MessageAgentRequest,
) -> Result<String, CoordinatorError> {
    let payload = CanonicalMessageFingerprint {
        kind: "message_agent",
        caller_agent_id: &req.caller_agent_id,
        target_agent_id: &req.target_agent_id,
        prompt: &req.prompt,
        execution_mode: "background",
        on_parent_complete: req.on_parent_complete,
        timeout_secs: req.timeout_secs,
        max_rounds: req.max_rounds,
        coalesce_key: req.coalesce_key.as_deref(),
    };
    serde_json::to_string(&payload)
        .map_err(|err| CoordinatorError::Store(Arc::new(StoreError::from(err))))
}

pub(super) fn fingerprint_spawn(req: &SpawnAgentRequest) -> Result<String, CoordinatorError> {
    let json = serialize_spawn_input(req)?;
    Ok(sha256_hex(json.as_bytes()))
}

pub(super) fn fingerprint_message(req: &MessageAgentRequest) -> Result<String, CoordinatorError> {
    let json = serialize_message_input(req)?;
    Ok(sha256_hex(json.as_bytes()))
}

pub(super) fn map_coordinator_error(
    err: CoordinatorError,
) -> tars_execution::collaboration::CollaborationError {
    use tars_execution::collaboration::CollaborationError;
    match &err {
        CoordinatorError::Cancelled => CollaborationError::Cancelled(err.to_string()),
        CoordinatorError::Narrowing(_)
        | CoordinatorError::DepthExceeded { .. }
        | CoordinatorError::CapabilityMismatch(_)
        | CoordinatorError::DedupConflict { .. }
        | CoordinatorError::PromptTooLarge { .. }
        | CoordinatorError::InputTooLarge { .. }
        | CoordinatorError::SelfDelegation
        | CoordinatorError::DelegationCycle
        | CoordinatorError::NotReusable(_) => CollaborationError::Rejected(err.to_string()),
        _ => CollaborationError::Failed(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tars_kernel::definition::ChildModelOverride;

    #[test]
    fn spawn_fingerprint_keeps_legacy_sorted_json_without_reordering_tool_arrays() {
        let req = ChildNarrowingRequest {
            model_override: Some(ChildModelOverride {
                extra_body: Some(serde_json::from_str(r#"{"z":{"c":1,"b":2},"a":0}"#).unwrap()),
                extra_tools: Some(vec![
                    serde_json::json!({"z":1,"a":2}),
                    serde_json::json!({"a":0}),
                ]),
                render_options: Some(serde_json::from_str(r#"{"z":false,"a":true}"#).unwrap()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let encoded = serde_json::to_string(&canonical_narrowing_view(&req)).unwrap();
        assert!(
            encoded.contains(r#""extra_body":{"a":0,"z":{"b":2,"c":1}}"#),
            "{encoded}"
        );
        assert!(encoded.contains(r#""extra_tools":[{"a":2,"z":1},{"a":0}]"#));
        assert!(encoded.contains(r#""render_options":{"a":true,"z":false}"#));
    }
}
