use super::types::*;
use crate::application::entry::Entry;
use crate::application::{ApplicationError, ManagedSession, MaterialVersion};
use crate::assembly::SessionDefinitionRuntimeExt;
use causa::kernel::{
    BlockContent, BlockId, CacheDirective, ContentPart, Context, ModelRef, Role, ToolCallPayload,
    ToolResultStatus::{Cancelled, TimedOut, UnknownOutcome},
};
use causa::protocol::translation::{
    anthropic::render_anthropic_messages, media::MediaSet,
    openai_chat::render_openai_chat_messages, openai_responses::render_openai_responses_input,
};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use tars_context::compact::HistoryRecordEntry;
use tars_execution::session::WorkRef;
use tars_kernel::definition::BuiltinTool;
use tars_kernel::definition::RenderOptions;
use tars_kernel::definition::SessionDefinition;
use tars_kernel::definition::WorkspaceTool;

pub(super) struct Scan {
    pub diagnosis: RepairDiagnosis,
    pub unpaired: Vec<BlockId>,
    pub fatal: bool,
}

enum DeferredBlockCheck {
    Immediate {
        kind: RepairIssueKind,
        block_id: Option<BlockId>,
        message: &'static str,
    },
    ToolResult {
        block_id: BlockId,
        media_spilled_ids: Vec<String>,
        media_fallback_error: Option<&'static str>,
        output_spilled_id: Option<String>,
        output_immediately_unsupported: bool,
    },
    MessageMedia {
        block_id: BlockId,
        media_spilled_ids: Vec<String>,
        fallback_error: Option<&'static str>,
    },
}

struct InMemoryScan {
    block_count: usize,
    items: Vec<DeferredBlockCheck>,
    unpaired: Vec<BlockId>,
    has_spilled: bool,
    has_immediate_issue: bool,
}

impl InMemoryScan {
    fn has_immediate_failure(&self) -> bool {
        self.has_immediate_issue || !self.unpaired.is_empty()
    }

    fn has_spilled_checks(&self) -> bool {
        self.has_spilled
    }

    fn resolve(self, artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>) -> Scan {
        let mut diagnosis = RepairDiagnosis {
            block_count: self.block_count,
            ..Default::default()
        };
        let spilled_missing = |artifact_id: &str| {
            artifacts.is_none_or(|store| store.verify_spilled_artifact(artifact_id).is_err())
        };
        for item in self.items {
            match item {
                DeferredBlockCheck::Immediate {
                    kind,
                    block_id,
                    message,
                } => {
                    diagnosis.push(kind, block_id, message);
                }
                DeferredBlockCheck::ToolResult {
                    block_id,
                    media_spilled_ids,
                    media_fallback_error,
                    output_spilled_id,
                    output_immediately_unsupported,
                } => {
                    let media_err = if media_spilled_ids.iter().any(|id| spilled_missing(id)) {
                        Some("Referenced media artifact is missing or unreadable")
                    } else {
                        media_fallback_error
                    };
                    if let Some(msg) = media_err {
                        diagnosis.push(RepairIssueKind::UnsupportedReference, Some(block_id), msg);
                    } else if output_immediately_unsupported
                        || output_spilled_id.as_deref().is_some_and(spilled_missing)
                    {
                        diagnosis.push(
                            RepairIssueKind::UnsupportedReference,
                            Some(block_id),
                            "Repair cannot resolve tool media or artifacts",
                        );
                    }
                }
                DeferredBlockCheck::MessageMedia {
                    block_id,
                    media_spilled_ids,
                    fallback_error,
                } => {
                    let msg = if media_spilled_ids.iter().any(|id| spilled_missing(id)) {
                        Some("Referenced media artifact is missing or unreadable")
                    } else {
                        fallback_error
                    };
                    if let Some(msg) = msg {
                        diagnosis.push(RepairIssueKind::UnsupportedReference, Some(block_id), msg);
                    }
                }
            }
        }
        let fatal = diagnosis.issue_count != 0;
        for &id in &self.unpaired {
            diagnosis.push(
                RepairIssueKind::UnpairedDeclaration,
                Some(id),
                "Declaration has no result; execution is not inferred",
            );
        }
        diagnosis.unpaired_count = self.unpaired.len();
        Scan {
            diagnosis,
            unpaired: self.unpaired,
            fatal,
        }
    }
}

/// Pure in-memory admission scan paired with any spilled artifact IDs that must
/// be verified against [`tars_context::ports::ArtifactArchiveReader`] outside locks.
pub(crate) struct PendingAdmissionCheck {
    scan: InMemoryScan,
    artifacts: Option<std::sync::Arc<dyn tars_context::ports::ArtifactArchiveReader>>,
}

impl PendingAdmissionCheck {
    pub(crate) fn prepare(
        context: &Context,
        history: &[HistoryRecordEntry],
        artifacts: Option<std::sync::Arc<dyn tars_context::ports::ArtifactArchiveReader>>,
        media_vault: Option<&tars_context::media::MediaVault>,
    ) -> Self {
        Self {
            scan: scan_in_memory(context, history, media_vault),
            artifacts,
        }
    }

    pub(crate) fn has_immediate_failure(&self) -> bool {
        self.scan.has_immediate_failure()
    }

    pub(crate) fn has_spilled_checks(&self) -> bool {
        self.scan.has_spilled_checks()
    }

    pub(crate) fn finish(self) -> Result<(), RepairError> {
        let diagnosis = self.scan.resolve(self.artifacts.as_deref()).diagnosis;
        if diagnosis.is_ready() {
            Ok(())
        } else {
            Err(RepairError::Materials(diagnosis))
        }
    }
}

enum MediaCheckStep {
    Valid,
    ImmediateError(&'static str),
    SpilledArtifact(String),
}

fn classify_media_ref(
    media: &causa::kernel::MediaRef,
    media_vault: Option<&tars_context::media::MediaVault>,
) -> MediaCheckStep {
    if tars_context::media::validate_managed_media_ref(media).is_err() {
        return MediaCheckStep::ImmediateError(
            "Repair cannot resolve unmanaged or invalid media reference",
        );
    }
    if tars_context::media::is_managed_media_ref(&media.reference) {
        if let Some(vault) = media_vault
            && !vault.contains(&media.reference)
        {
            return MediaCheckStep::ImmediateError(
                "Referenced managed media asset is missing from session vault",
            );
        }
        return MediaCheckStep::Valid;
    }
    if let Ok(artifact_id) = tars_kernel::ids::parse_spilled_artifact_id(&media.reference) {
        return MediaCheckStep::SpilledArtifact(artifact_id.to_owned());
    }
    MediaCheckStep::Valid
}

fn collect_media_steps(
    media_list: &[causa::kernel::MediaRef],
    media_vault: Option<&tars_context::media::MediaVault>,
) -> (Vec<String>, Option<&'static str>) {
    let mut spilled = Vec::new();
    for media in media_list {
        match classify_media_ref(media, media_vault) {
            MediaCheckStep::Valid => {}
            MediaCheckStep::SpilledArtifact(id) => spilled.push(id),
            MediaCheckStep::ImmediateError(msg) => return (spilled, Some(msg)),
        }
    }
    (spilled, None)
}

/// Check pairing and references without a session [`tars_context::media::MediaVault`].
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn scan(
    context: &Context,
    history: &[HistoryRecordEntry],
    artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
) -> Scan {
    scan_with_media(context, history, artifacts, None)
}

/// Check pairing and references. `history` is the session's rewrite record
/// index, `artifacts` is the session's artifact store, and `media_vault` is the
/// session's managed image vault when inspecting an agent.
pub(super) fn scan_with_media(
    context: &Context,
    history: &[HistoryRecordEntry],
    artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
) -> Scan {
    scan_in_memory(context, history, media_vault).resolve(artifacts)
}

fn scan_in_memory(
    context: &Context,
    history: &[HistoryRecordEntry],
    media_vault: Option<&tars_context::media::MediaVault>,
) -> InMemoryScan {
    let mut items = Vec::new();
    let mut has_spilled = false;
    let mut has_immediate_issue = false;
    let mut declarations = HashSet::new();
    let mut completed = HashSet::new();
    let mut wires = HashMap::new();
    for block in context.blocks() {
        let id = Some(block.id());
        match block.content() {
            BlockContent::ToolCall(call) => {
                declarations.insert(block.id());
                if call.tool_name.trim().is_empty() || !call.arguments.is_object() {
                    has_immediate_issue = true;
                    items.push(DeferredBlockCheck::Immediate {
                        kind: RepairIssueKind::InvalidDeclaration,
                        block_id: id,
                        message: "Tool declaration requires a name and object arguments",
                    });
                }
                let wire = block
                    .meta()
                    .provider_call_id
                    .clone()
                    .unwrap_or_else(|| block.id().0.to_string());
                if wire.is_empty() || wires.insert(wire, block.id()).is_some() {
                    has_immediate_issue = true;
                    items.push(DeferredBlockCheck::Immediate {
                        kind: RepairIssueKind::AmbiguousWireIdentity,
                        block_id: id,
                        message: "Tool wire identity is empty or reused",
                    });
                }
            }
            BlockContent::ToolResult(result) => {
                if !declarations.contains(&result.call_block_id) {
                    has_immediate_issue = true;
                    items.push(DeferredBlockCheck::Immediate {
                        kind: RepairIssueKind::OrphanResult,
                        block_id: id,
                        message: "Tool result requires an earlier declaration",
                    });
                }
                if !completed.insert(result.call_block_id) {
                    has_immediate_issue = true;
                    items.push(DeferredBlockCheck::Immediate {
                        kind: RepairIssueKind::DuplicateResult,
                        block_id: id,
                        message: "Multiple results answer the same declaration",
                    });
                }
                let (media_spilled_ids, media_fallback_error) =
                    collect_media_steps(&result.media, media_vault);
                let mut output_spilled_id = None;
                let mut output_immediately_unsupported = false;
                if let Some(artifact) = &result.output.artifact
                    && !crate::material::is_history_reference(history, &artifact.id)
                {
                    match tars_kernel::ids::parse_spilled_artifact_id(&artifact.id) {
                        Ok(artifact_id) => output_spilled_id = Some(artifact_id.to_owned()),
                        Err(_) => output_immediately_unsupported = true,
                    }
                }
                if media_spilled_ids.is_empty()
                    && let Some(msg) = media_fallback_error
                {
                    has_immediate_issue = true;
                    items.push(DeferredBlockCheck::Immediate {
                        kind: RepairIssueKind::UnsupportedReference,
                        block_id: id,
                        message: msg,
                    });
                } else if media_spilled_ids.is_empty()
                    && media_fallback_error.is_none()
                    && output_immediately_unsupported
                {
                    has_immediate_issue = true;
                    items.push(DeferredBlockCheck::Immediate {
                        kind: RepairIssueKind::UnsupportedReference,
                        block_id: id,
                        message: "Repair cannot resolve tool media or artifacts",
                    });
                } else if !media_spilled_ids.is_empty()
                    || media_fallback_error.is_some()
                    || output_spilled_id.is_some()
                    || output_immediately_unsupported
                {
                    has_spilled |= !media_spilled_ids.is_empty() || output_spilled_id.is_some();
                    has_immediate_issue |=
                        media_fallback_error.is_some() || output_immediately_unsupported;
                    items.push(DeferredBlockCheck::ToolResult {
                        block_id: block.id(),
                        media_spilled_ids,
                        media_fallback_error,
                        output_spilled_id,
                        output_immediately_unsupported,
                    });
                }
            }
            // Tool definitions carry no references; their position is checked
            // by the protocol render below.
            BlockContent::ToolChange(_) => {}
            BlockContent::Message { parts, .. } => {
                let mut media_spilled_ids = Vec::new();
                let mut fallback_error = None;
                for part in parts {
                    let ContentPart::Media(media) = part else {
                        continue;
                    };
                    match classify_media_ref(media, media_vault) {
                        MediaCheckStep::Valid => {}
                        MediaCheckStep::SpilledArtifact(spilled_id) => {
                            media_spilled_ids.push(spilled_id);
                        }
                        MediaCheckStep::ImmediateError(msg) => {
                            fallback_error = Some(msg);
                            break;
                        }
                    }
                }
                if media_spilled_ids.is_empty() {
                    if let Some(msg) = fallback_error {
                        has_immediate_issue = true;
                        items.push(DeferredBlockCheck::Immediate {
                            kind: RepairIssueKind::UnsupportedReference,
                            block_id: id,
                            message: msg,
                        });
                    }
                } else {
                    has_spilled = true;
                    has_immediate_issue |= fallback_error.is_some();
                    items.push(DeferredBlockCheck::MessageMedia {
                        block_id: block.id(),
                        media_spilled_ids,
                        fallback_error,
                    });
                }
            }
        }
    }
    let mut unpaired = Vec::new();
    for block in context.blocks() {
        if matches!(block.content(), BlockContent::ToolCall(_)) && !completed.contains(&block.id())
        {
            unpaired.push(block.id());
        }
    }
    InMemoryScan {
        block_count: context.blocks().len(),
        items,
        unpaired,
        has_spilled,
        has_immediate_issue,
    }
}

pub(super) fn render(
    context: &Context,
    definition: &SessionDefinition,
) -> Result<serde_json::Value, String> {
    let frame = context.frame();
    let media = MediaSet::new();
    // Only the materials are checked and no request is sent, so a session
    // without an output limit gets a stand-in: the Anthropic renderer rejects
    // a missing limit, which says nothing about the materials.
    let mut generation = definition.run_options().generation;
    generation.max_tokens = generation.max_tokens.or(Some(1));
    let model = ModelRef::new(&definition.model);
    let options = definition
        .protocol_render_options()
        .map_err(|error| bounded(&error.to_string(), 512))?;
    let res = match options {
        RenderOptions::Chat(options) => render_openai_chat_messages(
            &frame,
            &media,
            &generation,
            &model,
            CacheDirective::None,
            &options,
        ),
        RenderOptions::Responses(options) => render_openai_responses_input(
            &frame,
            &media,
            &generation,
            &model,
            CacheDirective::None,
            &options,
        ),
        RenderOptions::Anthropic(options) => render_anthropic_messages(
            &frame,
            &media,
            &generation,
            &model,
            CacheDirective::None,
            &options,
        ),
    };
    res.map_err(|error| bounded(&error.to_string(), 512))
}

pub(in crate::application) fn diagnose_with_media(
    context: &Context,
    history: &[HistoryRecordEntry],
    artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
    definition: &SessionDefinition,
) -> RepairDiagnosis {
    diagnose_frame(context, history, artifacts, media_vault, definition, false)
}

fn diagnose_frame(
    context: &Context,
    history: &[HistoryRecordEntry],
    artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
    definition: &SessionDefinition,
    require_frame: bool,
) -> RepairDiagnosis {
    let mut scan = scan_with_media(context, history, artifacts, media_vault);
    // Admission examines the old materials before the new input is appended.
    // Empty/text-only histories need no tool-exchange preflight and may be a
    // valid prefix of the next request even when not sendable on their own.
    let has_exchange = context.blocks().iter().any(|block| {
        matches!(
            block.content(),
            BlockContent::ToolCall(_) | BlockContent::ToolResult(_)
        )
    });
    if scan.diagnosis.is_ready()
        && (require_frame || has_exchange)
        && let Err(error) = render(context, definition)
    {
        scan.diagnosis
            .push(RepairIssueKind::ProtocolStructure, None, &error);
    }
    scan.diagnosis
}

pub(super) fn candidate_check_with_media(
    context: &Context,
    history: &[HistoryRecordEntry],
    artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
    definition: &SessionDefinition,
) -> Result<(), RepairError> {
    let diagnosis = diagnose_frame(context, history, artifacts, media_vault, definition, true);
    if diagnosis.is_ready() {
        Ok(())
    } else {
        Err(RepairError::Materials(diagnosis))
    }
}

#[cfg(test)]
pub(crate) fn admission_check_with_media(
    context: &Context,
    history: &[HistoryRecordEntry],
    artifacts: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
) -> Result<(), RepairError> {
    // New-key admission only needs the linear material pairing check. Full
    // rendering belongs to inspection/repair, not the synchronous input path.
    let diagnosis = scan_with_media(context, history, artifacts, media_vault).diagnosis;
    if diagnosis.is_ready() {
        Ok(())
    } else {
        Err(RepairError::Materials(diagnosis))
    }
}

pub(in crate::application) fn inspect_original_batch(
    engine: &tars_execution::session::TurnEngine,
    work: &WorkRef,
) -> Result<OriginalBatchPreview, ApplicationError> {
    Ok(engine.inspect_uncommitted(work, |standard, result, batch| {
        let adoption_error = super::plan::source_check(standard, result, batch).err();
        let warned = |entry: &causa::kernel::ToolCallEntry| {
            let (_, result) = entry.result()?;
            warning_kind(&entry.call().input.tool_name)
                .filter(|kind| match kind {
                    RepairWarningKind::Command => {
                        matches!(result.status, UnknownOutcome | TimedOut | Cancelled)
                    }
                    _ => result.status == UnknownOutcome,
                })
                .map(|kind| RepairWriteWarning {
                    call_block_id: result.call_block_id,
                    tool_name: entry.call().input.tool_name.clone(),
                    path: extract_call_path(&entry.call().input.arguments),
                    kind,
                })
        };
        let warnings: Vec<_> = batch
            .map(|b| b.results().iter().filter_map(warned).collect())
            .unwrap_or_default();
        let write_warnings_count = warnings.len();
        let external_warnings_count = warnings
            .iter()
            .filter(|warning| warning.kind == RepairWarningKind::External)
            .count();
        let command_warnings_count = warnings
            .iter()
            .filter(|warning| warning.kind == RepairWarningKind::Command)
            .count();
        OriginalBatchPreview {
            work: work.clone(),
            available: batch.is_some(),
            completed_count: batch.map_or(0, |batch| batch.completed_len()),
            pending_count: batch.map_or(0, |batch| batch.calls().len()),
            results: batch
                .into_iter()
                .flat_map(|batch| batch.results())
                .take(DISPLAY_LIMIT)
                .filter_map(|entry| {
                    entry.result().map(|(id, result)| {
                        let write_warning = warned(entry);
                        OriginalResultPreview {
                            result_id: *id,
                            call_block_id: result.call_block_id,
                            status: result.status.clone(),
                            excerpt: json_excerpt(result, 1024),
                            write_warning,
                        }
                    })
                })
                .collect(),
            adoption_error,
            write_warnings_count,
            external_warnings_count,
            command_warnings_count,
        }
    })?)
}

pub(super) fn count_assistant_sealed(blocks: &[causa::kernel::ContextBlock]) -> usize {
    blocks
        .iter()
        .filter_map(|block| match block.content() {
            BlockContent::Message {
                role: Role::Assistant,
                parts,
            } => Some(
                parts
                    .iter()
                    .filter(|part| matches!(part, ContentPart::Sealed(_)))
                    .count(),
            ),
            _ => None,
        })
        .sum()
}

fn build_inspection_extras(
    context: &Context,
    diagnosis: &RepairDiagnosis,
    original: Option<&OriginalBatchPreview>,
) -> (
    Vec<UnpairedDeclarationPreview>,
    usize,
    AutoRepairEligibility,
) {
    let thinking_block_count = count_assistant_sealed(context.blocks());
    let mut declarations: HashMap<BlockId, &ToolCallPayload> = HashMap::new();
    let mut completed: HashSet<BlockId> = HashSet::new();
    for block in context.blocks() {
        match block.content() {
            BlockContent::ToolCall(call) => {
                declarations.insert(block.id(), call);
            }
            BlockContent::ToolResult(result) => {
                completed.insert(result.call_block_id);
            }
            BlockContent::Message { .. } | BlockContent::ToolChange(_) => {}
        }
    }
    let unpaired_ids: Vec<BlockId> = context
        .blocks()
        .iter()
        .filter(|block| {
            matches!(block.content(), BlockContent::ToolCall(_)) && !completed.contains(&block.id())
        })
        .map(|block| block.id())
        .collect();

    let unpaired_calls = unpaired_ids
        .iter()
        .take(DISPLAY_LIMIT)
        .filter_map(|id| {
            let call = declarations.get(id)?;
            Some(UnpairedDeclarationPreview {
                call_block_id: *id,
                tool_name: call.tool_name.clone(),
                argument_summary: tars_execution::session::argument_summary(&call.arguments),
                warning_kind: warning_kind(&call.tool_name),
                path: extract_call_path(&call.arguments),
            })
        })
        .collect();

    let auto_repair = if diagnosis.is_ready() {
        AutoRepairEligibility::NotNeeded
    } else if diagnosis.issue_count != diagnosis.unpaired_count || unpaired_ids.is_empty() {
        AutoRepairEligibility::Blocked
    } else {
        let can_adopt =
            original.is_some_and(|batch| batch.available && batch.adoption_error.is_none());
        let adopt_original = can_adopt && original.is_some_and(|batch| batch.completed_count > 0);
        let settled: HashMap<BlockId, &OriginalResultPreview> = original
            .into_iter()
            .flat_map(|batch| batch.results.iter())
            .map(|result| (result.call_block_id, result))
            .collect();
        let mut file_write_count = 0usize;
        let mut command_count = 0usize;
        let mut external_count = 0usize;
        for id in &unpaired_ids {
            let Some(call) = declarations.get(id) else {
                external_count += 1;
                continue;
            };
            let kind = warning_kind(&call.tool_name);
            let builtin = is_builtin_tool(&call.tool_name);
            if kind.is_none() && builtin {
                continue;
            }
            if can_adopt
                && settled
                    .get(id)
                    .is_some_and(|result| result.write_warning.is_none())
            {
                continue;
            }
            match kind {
                Some(RepairWarningKind::FileWrite) => file_write_count += 1,
                Some(RepairWarningKind::Command) => command_count += 1,
                Some(RepairWarningKind::External) | None => external_count += 1,
            }
        }
        if file_write_count == 0 && command_count == 0 && external_count == 0 {
            AutoRepairEligibility::Safe { adopt_original }
        } else {
            AutoRepairEligibility::NeedsConfirmation {
                adopt_original,
                file_write_count,
                command_count,
                external_count,
            }
        }
    };

    (unpaired_calls, thinking_block_count, auto_repair)
}

pub(in crate::application) fn build_repair_inspection(
    version: MaterialVersion,
    context: &Context,
    diagnosis: RepairDiagnosis,
    original: Option<OriginalBatchPreview>,
) -> RepairInspection {
    let (unpaired_calls, thinking_block_count, auto_repair) =
        build_inspection_extras(context, &diagnosis, original.as_ref());
    RepairInspection {
        version,
        diagnosis,
        original,
        unpaired_calls,
        thinking_block_count,
        auto_repair,
    }
}

impl Entry {
    pub(in crate::application) fn inspect_root_repair(
        &self,
        work: Option<&WorkRef>,
    ) -> Result<RepairInspection, ApplicationError> {
        let state = self.lock();
        if state.lifecycle == crate::application::Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        let version = self.version(&state);
        let definition = self
            .effective_definition(&state)
            .expect("published definition");
        let (context, history, artifacts, original) = self
            .with_root_unit_mut(|unit| {
                let history = unit.history_entries();
                let artifacts = unit.effective_history_store();
                let context = unit.with_context(|context| {
                    self.cloned_snapshot();
                    context.clone()
                })?;
                let engine = unit.engine.as_ref().ok_or(ApplicationError::InstanceGone)?;
                let original = work
                    .map(|work| inspect_original_batch(engine, work))
                    .transpose()?;
                Ok::<_, ApplicationError>((context, history, artifacts, original))
            })
            .ok_or(ApplicationError::InstanceGone)??;
        drop(state);
        let diagnosis = diagnose_with_media(
            &context,
            &history,
            artifacts.as_deref(),
            Some(&self.media_vault),
            &definition,
        );
        Ok(build_repair_inspection(
            version, &context, diagnosis, original,
        ))
    }
}

impl ManagedSession {
    /// Inspect idle materials and optionally a retained original batch without claiming it.
    /// Performs local scans/rendering only; save-blocked materials remain inspectable.
    pub fn inspect_repair(
        &self,
        work: Option<&WorkRef>,
    ) -> Result<RepairInspection, ApplicationError> {
        self.entry.inspect_root_repair(work)
    }
}

pub(super) fn bounded(text: &str, limit: usize) -> String {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn json_excerpt(value: &impl serde::Serialize, limit: usize) -> String {
    struct Prefix {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for Prefix {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = bytes.len().min(self.limit.saturating_sub(self.bytes.len()));
            self.bytes.extend_from_slice(&bytes[..count]);
            if count != bytes.len() {
                return Err(io::Error::other("preview bound"));
            }
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = Prefix {
        bytes: Vec::with_capacity(limit),
        limit,
    };
    let _ = serde_json::to_writer(&mut output, value);
    bounded(&String::from_utf8_lossy(&output.bytes), limit)
}

// The explicit adoption allow-list for original results. New capabilities
// (including MCP) need a separately reviewed policy; adding a built-in tool
// variant must not widen it implicitly.
pub(super) fn is_builtin_tool(tool_name: &str) -> bool {
    match BuiltinTool::from_name(tool_name) {
        Some(
            BuiltinTool::Workspace(
                WorkspaceTool::ListDirectory
                | WorkspaceTool::ReadFile
                | WorkspaceTool::SearchText
                | WorkspaceTool::FindFiles
                | WorkspaceTool::WriteFile
                | WorkspaceTool::EditFile
                | WorkspaceTool::RunCommand,
            )
            | BuiltinTool::Recall
            | BuiltinTool::LoadSkill
            | BuiltinTool::RunCode
            | BuiltinTool::ReadCommandOutput
            | BuiltinTool::StopCommand
            | BuiltinTool::AskUser,
        ) => true,
        None => false,
    }
}

/// Which result status makes a warning relevant for its side-effect kind.
pub(super) fn warning_status_applies(
    kind: &RepairWarningKind,
    status: &causa::kernel::ToolResultStatus,
) -> bool {
    match kind {
        RepairWarningKind::FileWrite => *status == UnknownOutcome,
        RepairWarningKind::Command => {
            matches!(*status, UnknownOutcome | TimedOut | Cancelled)
        }
        RepairWarningKind::External => *status == UnknownOutcome,
    }
}

/// Which warning a tool call can carry: built-in writes may have changed a
/// file; every other non-builtin name may have had effects on its own server.
/// Built-in read-only tools carry no warning.
pub(super) fn warning_kind(tool_name: &str) -> Option<RepairWarningKind> {
    match BuiltinTool::from_name(tool_name) {
        Some(BuiltinTool::Workspace(WorkspaceTool::WriteFile | WorkspaceTool::EditFile)) => {
            Some(RepairWarningKind::FileWrite)
        }
        Some(BuiltinTool::Workspace(WorkspaceTool::RunCommand)) => Some(RepairWarningKind::Command),
        Some(
            BuiltinTool::Workspace(
                WorkspaceTool::ListDirectory
                | WorkspaceTool::ReadFile
                | WorkspaceTool::SearchText
                | WorkspaceTool::FindFiles,
            )
            | BuiltinTool::Recall
            | BuiltinTool::LoadSkill
            | BuiltinTool::RunCode
            | BuiltinTool::ReadCommandOutput
            | BuiltinTool::StopCommand
            | BuiltinTool::AskUser,
        ) => None,
        None => Some(RepairWarningKind::External),
    }
}

pub(super) fn extract_call_path(arguments: &serde_json::Value) -> String {
    arguments
        .get("path")
        .and_then(|v| v.as_str())
        .map(|p| bounded(p, 512))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::render;
    use causa::kernel::{BlockContent, Context, ContextBlock, Role};
    use tars_kernel::definition::CredentialRef;
    use tars_kernel::definition::Provider;
    use tars_kernel::definition::SessionDefinition;

    fn definition(render_options: serde_json::Value) -> SessionDefinition {
        SessionDefinition {
            provider: Provider::OpenAiChat,
            model: "fixture-model".into(),
            endpoint: None,
            credential: CredentialRef::Environment("PATH".into()),
            work_timeout_secs: Some(10),
            retained_work_capacity: 1,
            max_model_rounds: Some(1),
            max_tool_calls: Some(0),
            max_output_tokens: Some(7),
            reasoning_effort: None,
            enabled_reasoning_efforts: None,
            temperature: None,
            extra_body: Default::default(),
            max_model_attempts: None,
            render_options: render_options.as_object().cloned().unwrap_or_default(),
            workspace_root: None,
            tools: Vec::new(),
            tool_limits: Default::default(),
            write_limits: None,
            permission_mode: None,
            command: None,
            mcp_servers: Vec::new(),
            context_window: None,
            auto_compact: true,
            compact_threshold: 70,
            prompt_cache: true,
            prelude: Default::default(),
            code_execution: None,
        }
    }

    fn context() -> Context {
        Context::from_blocks(vec![ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::User, "hello"),
            Default::default(),
        )])
        .unwrap()
    }

    #[test]
    fn preflight_render_uses_the_saved_chat_render_options() {
        let default = render(&context(), &definition(serde_json::json!({}))).unwrap();
        assert_eq!(default["max_completion_tokens"], 7);
        assert!(default.get("max_tokens").is_none());

        let saved = render(
            &context(),
            &definition(serde_json::json!({"max_tokens_field": "max_tokens"})),
        )
        .unwrap();
        assert_eq!(saved["max_tokens"], 7);
        assert!(saved.get("max_completion_tokens").is_none());
    }

    #[test]
    fn preflight_render_uses_the_saved_responses_render_options() {
        let mut default_definition = definition(serde_json::json!({}));
        default_definition.provider = Provider::OpenAiResponses;
        let default = render(&context(), &default_definition).unwrap();
        assert_eq!(default["store"], false);

        let mut saved_definition = default_definition;
        saved_definition.render_options = serde_json::json!({"store": true})
            .as_object()
            .cloned()
            .unwrap();
        let saved = render(&context(), &saved_definition).unwrap();
        assert_eq!(saved["store"], true);
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test]
    fn run_command_is_builtin_and_carries_a_command_warning() {
        assert!(is_builtin_tool("run_command"));
        assert_eq!(
            warning_kind("run_command"),
            Some(RepairWarningKind::Command)
        );
        let warning = RepairWriteWarning {
            call_block_id: causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
            tool_name: "run_command".into(),
            path: String::new(),
            kind: RepairWarningKind::Command,
        };
        assert!(warning.advice().contains("may have executed"));
        assert!(warning_status_applies(
            &RepairWarningKind::Command,
            &causa::kernel::ToolResultStatus::TimedOut
        ));
        assert!(warning_status_applies(
            &RepairWarningKind::Command,
            &causa::kernel::ToolResultStatus::Cancelled
        ));
        assert!(warning_status_applies(
            &RepairWarningKind::Command,
            &causa::kernel::ToolResultStatus::UnknownOutcome
        ));
        assert!(!warning_status_applies(
            &RepairWarningKind::Command,
            &causa::kernel::ToolResultStatus::Succeeded
        ));
    }

    #[test]
    fn recall_and_load_skill_are_builtin_and_carry_no_external_warning() {
        for name in [
            BuiltinTool::Recall.name(),
            BuiltinTool::LoadSkill.name(),
            BuiltinTool::AskUser.name(),
            WorkspaceTool::ListDirectory.name(),
            WorkspaceTool::ReadFile.name(),
            WorkspaceTool::SearchText.name(),
            WorkspaceTool::FindFiles.name(),
        ] {
            assert!(is_builtin_tool(name), "{name} must be builtin");
            assert_eq!(warning_kind(name), None, "{name} must not warn");
        }
        for name in [
            WorkspaceTool::WriteFile.name(),
            WorkspaceTool::EditFile.name(),
        ] {
            assert!(is_builtin_tool(name));
            assert_eq!(warning_kind(name), Some(RepairWarningKind::FileWrite));
        }
        assert!(!is_builtin_tool("mcp_fx_echo"));
        assert_eq!(
            warning_kind("mcp_fx_echo"),
            Some(RepairWarningKind::External)
        );
    }
}
