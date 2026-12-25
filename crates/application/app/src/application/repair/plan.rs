use super::inspect::{
    candidate_check_with_media, count_assistant_sealed, diagnose_with_media, extract_call_path,
    is_builtin_tool, scan_with_media, warning_kind, warning_status_applies,
};
use super::types::*;
use crate::application::entry::Entry;
use crate::application::{ApplicationError, ManagedSession, MaterialVersion};
use causa::kernel::{
    BlockContent, BlockId, BlockMeta, ContentPart, Context, ContextBlock, Role, ToolBatch,
    ToolCallPayload,
};
use causa::runtime::{TurnInterruption, TurnResult, new_block_id};
use std::collections::{HashMap, HashSet};
use tars_execution::session::{SessionError, WorkRef, WorkResult};
use tars_kernel::definition::{BuiltinTool, SessionDefinition, WorkspaceTool};

/// Strip trailing `ContentPart::Sealed` parts from the interrupted assistant tail when all
/// tail `ToolCall` declarations were removed (`adopted.is_empty()`), leaving no visible
/// `Text`/`Media` or remaining `ToolCall` after those `Sealed` items.
///
/// Earlier completed turns and any `Sealed` item followed by non-whitespace assistant
/// `Text`/`Media` remain untouched.
fn clean_trailing_orphan_sealed(mut blocks: Vec<ContextBlock>) -> (Vec<ContextBlock>, usize) {
    let tail_start = blocks
        .iter()
        .rposition(|block| {
            !matches!(
                block.content(),
                BlockContent::Message {
                    role: Role::Assistant,
                    ..
                }
            )
        })
        .map_or(0, |index| index + 1);
    if tail_start >= blocks.len() {
        return (blocks, 0);
    }

    let mut cleaned = 0usize;
    let mut has_following_visible_output = false;
    let mut rewritten_tail: Vec<ContextBlock> = Vec::with_capacity(blocks.len() - tail_start);

    for block in blocks.drain(tail_start..).rev() {
        let BlockContent::Message { role, parts } = block.content() else {
            unreachable!("tail_start guarantees assistant message blocks");
        };
        let mut kept_rev: Vec<ContentPart> = Vec::with_capacity(parts.len());
        let mut removed_any = false;
        for part in parts.iter().rev() {
            match part {
                ContentPart::Text(text) if !text.0.trim().is_empty() => {
                    has_following_visible_output = true;
                    kept_rev.push(part.clone());
                }
                ContentPart::Media(_) => {
                    has_following_visible_output = true;
                    kept_rev.push(part.clone());
                }
                ContentPart::Sealed(_) => {
                    if has_following_visible_output {
                        kept_rev.push(part.clone());
                    } else {
                        removed_any = true;
                        cleaned += 1;
                    }
                }
                ContentPart::Text(_) => {
                    kept_rev.push(part.clone());
                }
            }
        }
        if !removed_any {
            rewritten_tail.push(block);
            continue;
        }
        kept_rev.reverse();
        let has_remaining_content = kept_rev.iter().any(|part| match part {
            ContentPart::Text(text) => !text.0.trim().is_empty(),
            ContentPart::Media(_) | ContentPart::Sealed(_) => true,
        });
        if has_remaining_content {
            rewritten_tail.push(ContextBlock::new(
                new_block_id(),
                BlockContent::Message {
                    role: *role,
                    parts: kept_rev,
                },
                block.meta().clone(),
            ));
        }
    }

    rewritten_tail.reverse();
    blocks.extend(rewritten_tail);
    (blocks, cleaned)
}

pub(in crate::application) fn source_check(
    standard: bool,
    result: &WorkResult,
    batch: Option<&ToolBatch>,
) -> Result<(), RepairError> {
    if !standard
        || !matches!(
            result,
            WorkResult::Run(TurnResult::Interrupted {
                cause: TurnInterruption::Cancelled { .. }
                    | TurnInterruption::DeadlineExceeded { .. }
            })
        )
    {
        return Err(RepairError::UnsupportedSource);
    }
    let batch = batch.ok_or(RepairError::OriginalUnavailable)?;
    // MCP and other external calls resolve on their own server, whose side of
    // a cancellation is not controlled here, so their results are never adopted.
    if batch
        .results()
        .iter()
        .chain(batch.calls())
        .any(|entry| !is_builtin_tool(&entry.call().input.tool_name))
    {
        return Err(RepairError::NonBuiltinCalls);
    }
    batch.validate().map_err(|_| RepairError::InvalidOriginal)
}

pub(in crate::application) fn definition_allows_builtin_tool(
    definition: &SessionDefinition,
    tool_name: &str,
) -> bool {
    match BuiltinTool::from_name(tool_name) {
        Some(BuiltinTool::Workspace(tool)) => definition.tools.contains(&tool),
        Some(BuiltinTool::ReadCommandOutput | BuiltinTool::StopCommand) => {
            definition.tools.contains(&WorkspaceTool::RunCommand)
        }
        Some(BuiltinTool::RunCode) => definition.code_execution.is_some(),
        Some(BuiltinTool::LoadSkill) => definition.prelude.skills_enabled,
        Some(BuiltinTool::WebSearch) => definition.web_search != Some(false),
        Some(BuiltinTool::ToolSearch) => {
            definition.tool_search.mode != tars_kernel::definition::ToolSearchMode::Off
        }
        Some(BuiltinTool::Recall | BuiltinTool::AskUser) => true,
        None => false,
    }
}

// This strict subset covers the standard runner's atomic result append. It
// never rearranges a middle exchange or borrows results from another batch.
fn validate_original(
    context: &Context,
    definition: &SessionDefinition,
    batch: &CapturedBatch,
    unpaired: &[BlockId],
) -> Result<(), RepairError> {
    let declarations: HashMap<_, _> = context
        .blocks()
        .iter()
        .filter_map(|block| {
            if let BlockContent::ToolCall(call) = block.content() {
                Some((block.id(), call))
            } else {
                None
            }
        })
        .collect();
    let ids = &batch.declaration_ids;
    if ids.is_empty() || ids.len() != unpaired.len() || unpaired.iter().any(|id| !ids.contains(id))
    {
        return Err(RepairError::InvalidOriginal);
    }
    let first = context
        .blocks()
        .iter()
        .position(|block| ids.contains(&block.id()))
        .ok_or(RepairError::InvalidOriginal)?;
    if context.blocks()[first..].iter().any(|block| {
        !matches!(block.content(), BlockContent::ToolCall(_)) || !ids.contains(&block.id())
    }) {
        return Err(RepairError::InvalidOriginal);
    }
    for (call_block_id, input, has_result_notes) in &batch.entries {
        if declarations.get(call_block_id).copied() != Some(input)
            || *has_result_notes
            // The allow-list in `is_builtin_tool` is the reviewed adoption
            // scope; extending WorkspaceTool alone cannot grant result adoption.
            || !is_builtin_tool(&input.tool_name)
            || !definition_allows_builtin_tool(definition, &input.tool_name)
        {
            return Err(RepairError::InvalidOriginal);
        }
    }
    Ok(())
}

pub(in crate::application) struct BuiltRepairPlan {
    pub(in crate::application) candidate: Context,
    pub(in crate::application) summary: RepairSummary,
}

pub(in crate::application) struct CapturedBatch {
    declaration_ids: HashSet<BlockId>,
    entries: Vec<(BlockId, ToolCallPayload, bool)>,
    results: HashMap<BlockId, ContextBlock>,
}

pub(in crate::application) type UncommittedSnapshot =
    Option<Result<CapturedBatch, ApplicationError>>;

/// Capture any uncommitted [`ToolBatch`] required by `mode` while holding the
/// engine lock, deferring error reporting until `scan_with_media` establishes
/// that repair is actually needed.
pub(in crate::application) fn capture_uncommitted_for_mode(
    engine: Option<&tars_execution::session::TurnEngine>,
    mode: &RepairMode,
) -> UncommittedSnapshot {
    match mode {
        RepairMode::RemoveUnpaired => None,
        RepairMode::AdoptOriginal(work) => Some(match engine {
            None => Err(RepairError::OriginalUnavailable.into()),
            Some(engine) => engine
                .inspect_uncommitted(work, |standard, result, batch| {
                    source_check(standard, result, batch)?;
                    let batch = batch.expect("checked original");
                    let declaration_ids = batch.declaration_ids().into_iter().collect();
                    let entries = batch
                        .results()
                        .iter()
                        .chain(batch.calls())
                        .map(|entry| {
                            let call = entry.call();
                            (
                                call.call_block_id,
                                call.input.clone(),
                                !call.result_notes.is_empty(),
                            )
                        })
                        .collect();
                    let results = batch
                        .results()
                        .iter()
                        .map(|entry| {
                            let (id, payload) = entry.result().expect("validated result");
                            (
                                payload.call_block_id,
                                ContextBlock::new(
                                    *id,
                                    BlockContent::ToolResult(payload.clone()),
                                    BlockMeta::default(),
                                ),
                            )
                        })
                        .collect();
                    Ok::<_, RepairError>(CapturedBatch {
                        declaration_ids,
                        entries,
                        results,
                    })
                })
                .map_err(ApplicationError::from)
                .and_then(|inner| inner.map_err(ApplicationError::from)),
        }),
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::application) fn build_repair_plan_from_snapshot(
    context: &Context,
    history: &[tars_context::compact::HistoryRecordEntry],
    artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
    definition: &SessionDefinition,
    uncommitted: UncommittedSnapshot,
    mode: &RepairMode,
) -> Result<BuiltRepairPlan, ApplicationError> {
    let scan = scan_with_media(context, history, artifacts, media_vault);
    if scan.fatal {
        return Err(RepairError::Materials(scan.diagnosis).into());
    }
    if scan.unpaired.is_empty() {
        let diagnosis = diagnose_with_media(context, history, artifacts, media_vault, definition);
        if !diagnosis.is_ready() {
            return Err(RepairError::Materials(diagnosis).into());
        }
        return Err(RepairError::NotNeeded.into());
    }
    let results = match uncommitted {
        None => HashMap::new(),
        Some(batch_res) => {
            let batch = batch_res?;
            validate_original(context, definition, &batch, &scan.unpaired)?;
            batch.results
        }
    };
    let declarations: HashMap<BlockId, ToolCallPayload> = context
        .blocks()
        .iter()
        .filter_map(|block| {
            if let BlockContent::ToolCall(call) = block.content() {
                Some((block.id(), call.clone()))
            } else {
                None
            }
        })
        .collect();
    let require_unknown = matches!(mode, RepairMode::AdoptOriginal(_));
    let warnings: Vec<RepairWriteWarning> = scan
        .unpaired
        .iter()
        .filter_map(|id| {
            let call = declarations.get(id)?;
            let kind = warning_kind(&call.tool_name)?;
            if require_unknown {
                let Some(BlockContent::ToolResult(payload)) =
                    results.get(id).map(|block| block.content())
                else {
                    return None;
                };
                if !warning_status_applies(&kind, &payload.status) {
                    return None;
                }
            }
            Some(RepairWriteWarning {
                call_block_id: *id,
                tool_name: call.tool_name.clone(),
                path: extract_call_path(&call.arguments),
                kind,
            })
        })
        .collect();
    let write_warnings_count = warnings.len();
    let external_warnings_count = warnings
        .iter()
        .filter(|warning| warning.kind == RepairWarningKind::External)
        .count();
    let command_warnings_count = warnings
        .iter()
        .filter(|warning| warning.kind == RepairWarningKind::Command)
        .count();
    let write_warnings: Vec<RepairWriteWarning> =
        warnings.into_iter().take(DISPLAY_LIMIT).collect();
    let removed: Vec<_> = scan
        .unpaired
        .iter()
        .filter(|id| !results.contains_key(id))
        .copied()
        .collect();
    let removed_set: HashSet<_> = removed.iter().copied().collect();
    let original_blocks = context.blocks().len();
    let mut blocks: Vec<_> = context
        .clone()
        .into_blocks()
        .into_iter()
        .filter(|block| !removed_set.contains(&block.id()))
        .collect();
    let mut results = results;
    let mut adopted = Vec::new();
    for id in &scan.unpaired {
        if let Some(result) = results.remove(id) {
            adopted.push(result.id());
            blocks.push(result);
        }
    }
    let cleaned_orphan_thinking_count = if adopted.is_empty() {
        let (cleaned_blocks, cleaned) = clean_trailing_orphan_sealed(blocks);
        blocks = cleaned_blocks;
        cleaned
    } else {
        0
    };
    let preserved_thinking_count = count_assistant_sealed(&blocks);
    let explanation_id = new_block_id();
    let mut explanation = serde_json::json!({
        "application": "tars", "action": "material_repair",
        "removed_declaration_ids": removed, "adopted_original_result_ids": adopted,
        "preserved_thinking_count": preserved_thinking_count,
        "cleaned_orphan_thinking_count": cleaned_orphan_thinking_count,
        "meaning": "Declarations were removed only from future request materials. This does not establish whether operations occurred. Original work states and result statuses remain unchanged. No old work was resumed or executed.",
    });
    if write_warnings_count > 0 {
        explanation["side_effect_caution"] = serde_json::json!(
            "Interrupted write, command, or external calls may have had effects before interruption. Inspect affected workspace files or external state before repeating non-idempotent operations."
        );
    }
    blocks.push(ContextBlock::new(
        explanation_id,
        BlockContent::text(Role::System, explanation.to_string()),
        BlockMeta::from_source("application:tars:material-repair"),
    ));
    let candidate = Context::from_blocks(blocks)
        .map_err(|failure| SessionError::ContextEdit(failure.reason))?;
    candidate_check_with_media(&candidate, history, artifacts, media_vault, definition)?;
    let summary = RepairSummary {
        original_blocks,
        candidate_blocks: candidate.blocks().len(),
        removed_count: removed.len(),
        removed: removed.into_iter().take(DISPLAY_LIMIT).collect(),
        adopted_count: adopted.len(),
        adopted: adopted.into_iter().take(DISPLAY_LIMIT).collect(),
        explanation_id,
        write_warnings_count,
        external_warnings_count,
        command_warnings_count,
        write_warnings,
        preserved_thinking_count,
        cleaned_orphan_thinking_count,
    };
    Ok(BuiltRepairPlan { candidate, summary })
}

impl Entry {
    pub(in crate::application) fn plan_root_repair(
        &self,
        mode: RepairMode,
    ) -> Result<RepairPlan, ApplicationError> {
        let state = self.lock();
        self.new_mutation(&state)?;
        let base = self.version(&state);
        let definition = self
            .effective_definition(&state)
            .expect("published definition");
        let (claims_revision, context, history, artifacts, media_vault, uncommitted) = self
            .with_root_unit_mut(|unit| {
                let history = unit.history_entries();
                let artifacts = unit.effective_history_store();
                let media_vault = unit.media_vault.clone();
                let engine = unit.engine.as_mut().expect("published owner");
                let claims_revision = engine.claims_revision();
                let context = engine.with_context(|context| {
                    self.cloned_snapshot();
                    context.clone()
                })?;
                let uncommitted = capture_uncommitted_for_mode(Some(engine), &mode);
                Ok::<_, ApplicationError>((
                    claims_revision,
                    context,
                    history,
                    artifacts,
                    media_vault,
                    uncommitted,
                ))
            })
            .ok_or(ApplicationError::InstanceGone)??;
        drop(state);
        let built = build_repair_plan_from_snapshot(
            &context,
            &history,
            artifacts.as_deref(),
            Some(&media_vault),
            &definition,
            uncommitted,
            &mode,
        )?;
        Ok(RepairPlan {
            base,
            claims_revision,
            mode,
            candidate: built.candidate,
            summary: built.summary,
            clear_observations_on_apply: false,
        })
    }

    pub(in crate::application) fn apply_root_repair(
        &self,
        plan: &RepairPlan,
    ) -> Result<MaterialVersion, ApplicationError> {
        let candidate = plan.candidate.clone();
        let mut state = self.lock();
        if plan.base.target != self.target {
            return Err(ApplicationError::StaleInstance);
        }
        if plan.base != self.version(&state) {
            return Err(ApplicationError::StaleMaterial);
        }
        self.new_mutation(&state)?;
        let workspace_tools = self
            .with_root_unit(|unit| {
                let engine = unit.engine.as_ref().expect("published owner");
                if plan.claims_revision != engine.claims_revision() {
                    return Err(ApplicationError::from(RepairError::StaleEvidence));
                }
                if let RepairMode::AdoptOriginal(work) = &plan.mode {
                    engine.inspect_uncommitted(work, source_check)??;
                }
                Ok::<_, ApplicationError>(unit.resources.as_ref().and_then(|r| r.workspace_tools()))
            })
            .ok_or(ApplicationError::InstanceGone)??;
        let file_write_warnings = plan.summary.write_warnings_count
            > plan.summary.external_warnings_count + plan.summary.command_warnings_count;
        self.cloned_snapshot();
        let version = self.commit_root_materials(&mut state, candidate)?;
        if plan.clear_observations_on_apply
            && file_write_warnings
            && let Some(wt) = workspace_tools
        {
            wt.clear_observations();
        }
        Ok(version)
    }
}

impl ManagedSession {
    /// Prepare an immutable, locally validated candidate without consuming a batch.
    /// This copies materials and may render them; call off the interactive draw path.
    pub fn plan_repair(&self, mode: RepairMode) -> Result<RepairPlan, ApplicationError> {
        self.entry.plan_root_repair(mode)
    }

    /// Inspect and, when permitted by [`AutoRepairEligibility`] (optionally
    /// including `allow_side_effects`), build a validated [`RepairPlan`] ready
    /// for [`Self::apply_repair`]. Returns `Ok(None)` when confirmation is
    /// required or repair is not needed / blocked.
    pub fn plan_auto_repair(
        &self,
        work: Option<&WorkRef>,
        allow_side_effects: bool,
    ) -> Result<Option<RepairPlan>, ApplicationError> {
        let inspection = self.inspect_repair(work)?;
        let Some(adopt_original) = inspection.auto_repair.auto_mode(allow_side_effects) else {
            return Ok(None);
        };
        let mode = match (adopt_original, work) {
            (true, Some(work)) => RepairMode::AdoptOriginal(work.clone()),
            _ => RepairMode::RemoveUnpaired,
        };
        let mut plan = self.plan_repair(mode)?;
        if matches!(
            inspection.auto_repair,
            AutoRepairEligibility::NeedsConfirmation { .. }
        ) {
            plan.clear_observations_on_apply = true;
        }
        Ok(Some(plan))
    }

    /// Apply exactly the previewed candidate under the shared mutation/save gate.
    /// Does not start work, claim/forget original results, or wait for persistence.
    /// Call `wait_saved` before sending a new work to a persistent instance.
    pub fn apply_repair(&self, plan: &RepairPlan) -> Result<MaterialVersion, ApplicationError> {
        self.entry.apply_root_repair(plan)
    }
}
