use super::state::Key;
use crate::text::GuardWindow;
use causa::kernel::BlockId;
#[cfg(test)]
use causa::runtime::new_block_id;
use std::path::PathBuf;
use tars_app::{
    application::{
        AutoRepairEligibility, RepairInspection, RepairMode, RepairPlan, RepairWarningKind,
        RepairWriteWarning, UnpairedDeclarationPreview,
    },
    session::WorkRef,
};

#[derive(Clone, Debug)]
pub(crate) struct PendingRepairSubmit {
    pub(super) text: String,
    pub(super) clear_editor_on_submit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RepairOptionKind {
    RepairAndSend { adopt: bool },
    AlwaysWorkspaceAndSend { adopt: bool },
    RepairOnly { adopt: bool },
    Cancel,
}

impl RepairOptionKind {
    pub(crate) fn adopt(&self) -> Option<bool> {
        match self {
            Self::RepairAndSend { adopt }
            | Self::AlwaysWorkspaceAndSend { adopt }
            | Self::RepairOnly { adopt } => Some(*adopt),
            Self::Cancel => None,
        }
    }

    pub(crate) fn sends_pending(&self) -> bool {
        matches!(
            self,
            Self::RepairAndSend { .. } | Self::AlwaysWorkspaceAndSend { .. }
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RepairOption {
    pub(crate) kind: RepairOptionKind,
    pub(crate) label: String,
    pub(crate) detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepairRiskTone {
    FileWrite,
    Command,
    External,
}

#[derive(Clone, Debug)]
pub(crate) struct RepairCallRow {
    pub(crate) label: String,
    pub(crate) risk_badge: Option<(&'static str, RepairRiskTone)>,
}

pub(super) struct AutoRepairCheckOutcome {
    pub(super) inspection: RepairInspection,
    pub(super) workspace_auto_repair: bool,
    pub(super) auto_apply: bool,
    pub(super) plan: Option<RepairPlan>,
    pub(super) save_error: Option<String>,
    pub(super) plan_error: Option<String>,
}

pub(super) fn warning_hint(warning: &RepairWriteWarning) -> String {
    format!("  {}", warning.advice())
}

/// Aggregate lines per warning kind; `suffix` closes each line ("." or ":").
pub(super) fn warning_total_lines(
    total: usize,
    external: usize,
    command: usize,
    suffix: &str,
) -> Vec<String> {
    let writes = total.saturating_sub(external + command);
    let mut lines = Vec::new();
    if writes > 0 {
        lines.push(format!(
            "{writes} write call(s) may have changed files before interruption; read them again before continuing{suffix}"
        ));
    }
    if command > 0 {
        lines.push(format!(
            "{command} command call(s) may have executed before interruption; check the workspace before continuing{suffix}"
        ));
    }
    if external > 0 {
        lines.push(format!(
            "{external} external call(s) may have caused external side effects; check the server state before continuing{suffix}"
        ));
    }
    lines
}

pub(super) fn format_call_row(call: &UnpairedDeclarationPreview) -> RepairCallRow {
    let parsed_args = serde_json::from_str::<serde_json::Value>(&call.argument_summary).ok();
    let (title, target) = crate::transcript::friendly_tool_title_and_target(
        &call.tool_name,
        parsed_args.as_ref(),
        Some(&call.argument_summary),
        None,
    );
    let label = match target {
        Some(target) if !target.is_empty() => format!("{title}  {target}"),
        _ => title,
    };
    let risk_badge = call.warning_kind.map(|kind| match kind {
        RepairWarningKind::FileWrite => ("[may have modified file]", RepairRiskTone::FileWrite),
        RepairWarningKind::Command => ("[may have executed]", RepairRiskTone::Command),
        RepairWarningKind::External => ("[external side effects]", RepairRiskTone::External),
    });
    RepairCallRow { label, risk_badge }
}

pub(super) fn build_detail_lines(
    inspection: &RepairInspection,
    save_error: Option<&str>,
) -> Vec<String> {
    let diagnosis = &inspection.diagnosis;
    let mut lines = vec![format!(
        "{} blocks · {} unpaired declarations · {} issues · {} thinking block(s)",
        diagnosis.block_count,
        diagnosis.unpaired_count,
        diagnosis.issue_count,
        inspection.thinking_block_count
    )];
    if diagnosis.is_ready() {
        lines.push(
            "No structural repair is needed. Esc returns to the draft; sending starts a new work."
                .into(),
        );
    } else if let Some(original) = &inspection.original
        && original.adoption_error.is_some()
    {
        lines.push(
            "Action needed: partial results from spawn_agent or MCP cannot be adopted. Removing unanswered calls lets you continue."
                .into(),
        );
    }
    if let Some(error) = save_error {
        lines.push(format!(
            "Save/lifecycle needs attention before applying: {error}"
        ));
    }
    lines.extend(diagnosis.issues.iter().map(|issue| {
        format!(
            "{:?} {:?}: {}",
            issue.kind,
            issue.block_id.map(|id| id.0),
            issue.message
        )
    }));
    if diagnosis.issue_count > diagnosis.issues.len() {
        lines.push("Diagnostic display is limited to the first 128 items.".into());
    }
    match &inspection.original {
        None => lines
            .push("No original work batch in this view. Reopening restores materials only.".into()),
        Some(original) => {
            lines.push(format!(
                "Original work {}: batch available {} · {} results · {} pending",
                original.work.turn_id.0,
                original.available,
                original.completed_count,
                original.pending_count
            ));
            if let Some(error) = &original.adoption_error {
                lines.push(format!("Original-result adoption unavailable: {error}"));
            }
            for result in &original.results {
                lines.push(format!(
                    "Original result {} → {}: {:?}",
                    result.result_id.0, result.call_block_id.0, result.status
                ));
                lines.push(format!(
                    "Result excerpt (up to 1024 bytes): {}",
                    result.excerpt
                ));
                if let Some(warning) = &result.write_warning {
                    lines.push(warning_hint(warning));
                }
            }
            lines.extend(warning_total_lines(
                original.write_warnings_count,
                original.external_warnings_count,
                original.command_warnings_count,
                ".",
            ));
        }
    }
    lines.extend([
        "Removal only excludes unpaired declarations from future requests; it does not establish non-execution.".into(),
        "Removing declarations does not adopt original uncommitted results. Context exports exclude that original batch.".into(),
        "Original work states and UnknownOutcome results stay unchanged. Viewing and planning execute nothing.".into(),
    ]);
    lines
}

pub(super) fn build_plan_detail_lines(plan: &RepairPlan) -> Vec<String> {
    let summary = plan.summary();
    let mode = match plan.mode() {
        RepairMode::RemoveUnpaired => "Remove unpaired declarations",
        RepairMode::AdoptOriginal(_) => "Adopt original results",
    };
    let mut lines = vec![
        format!("Preview: {mode}"),
        format!(
            "{} → {} blocks · remove {} declarations · adopt {} original results · preserve {} thinking · clean {} orphan thinking",
            summary.original_blocks,
            summary.candidate_blocks,
            summary.removed_count,
            summary.adopted_count,
            summary.preserved_thinking_count,
            summary.cleaned_orphan_thinking_count
        ),
    ];
    lines.extend(
        summary
            .removed
            .iter()
            .map(|id| format!("Remove declaration {}", id.0)),
    );
    lines.extend(
        summary
            .adopted
            .iter()
            .map(|id| format!("Adopt original result {}", id.0)),
    );
    lines.extend(warning_total_lines(
        summary.write_warnings_count,
        summary.external_warnings_count,
        summary.command_warnings_count,
        ":",
    ));
    for warning in &summary.write_warnings {
        lines.push(warning_hint(warning));
    }
    if summary.write_warnings_count > summary.write_warnings.len() {
        lines.push("Warning display limited to 128 items.".into());
    }
    if summary.removed_count > summary.removed.len()
        || summary.adopted_count > summary.adopted.len()
    {
        lines.push(
            "Each identity list displays at most 128 items; counts above include all items.".into(),
        );
    }
    lines.extend([
        format!("Add application explanation {}", summary.explanation_id.0),
        "Retained blocks keep their identities, contents and order. Original result statuses are preserved.".into(),
        "Removed declarations do not prove an operation never ran; their unadopted results stay only in the retained original work.".into(),
        "Enter applies exactly this versioned preview and waits for saving.".into(),
    ]);
    lines
}

pub(super) fn build_plan_summary_line(plan: &RepairPlan) -> String {
    let s = plan.summary();
    let mut parts = Vec::new();
    if s.adopted_count > 0 {
        parts.push(format!("adopt {} result(s)", s.adopted_count));
    }
    if s.removed_count > 0 {
        parts.push(format!("remove {} call(s)", s.removed_count));
    }
    if s.preserved_thinking_count > 0 {
        parts.push(format!("preserve {} thinking", s.preserved_thinking_count));
    }
    if s.cleaned_orphan_thinking_count > 0 {
        parts.push(format!(
            "clean {} orphan thinking",
            s.cleaned_orphan_thinking_count
        ));
    }
    format!("Ready: {}", parts.join(" · "))
}

pub(super) fn build_options(
    inspection: &RepairInspection,
    has_pending_submit: bool,
    workspace_bound: bool,
    workspace_auto_repair: bool,
) -> Vec<RepairOption> {
    if inspection.diagnosis.is_ready()
        || inspection.auto_repair == AutoRepairEligibility::Blocked
        || inspection.diagnosis.unpaired_count == 0
    {
        return Vec::new();
    }

    let can_adopt = inspection
        .original
        .as_ref()
        .is_some_and(|orig| orig.available && orig.adoption_error.is_none());
    let completed = inspection
        .original
        .as_ref()
        .map_or(0, |orig| orig.completed_count);
    let recommended_adopt = can_adopt && completed > 0;
    let unpaired = inspection.diagnosis.unpaired_count;

    let mut options = Vec::new();
    if has_pending_submit {
        let primary_label = if recommended_adopt {
            format!("Keep {completed} completed result(s) & send your message (Recommended)")
        } else {
            format!("Remove {unpaired} interrupted call(s) & send your message (Recommended)")
        };
        let primary_detail = if recommended_adopt {
            "Adopts verified completed results, drops pending calls, saves, and submits your prompt."
                .to_owned()
        } else {
            "Excludes unanswered calls cleanly, preserves history, saves, and submits your prompt."
                .to_owned()
        };
        options.push(RepairOption {
            kind: RepairOptionKind::RepairAndSend {
                adopt: recommended_adopt,
            },
            label: primary_label,
            detail: primary_detail,
        });

        if workspace_bound && !workspace_auto_repair {
            options.push(RepairOption {
                kind: RepairOptionKind::AlwaysWorkspaceAndSend {
                    adopt: recommended_adopt,
                },
                label: "Always auto-repair in this workspace & send your message".to_owned(),
                detail: "Saves this choice in TARS SQLite for this workspace and warns in transcript on side effects.".to_owned(),
            });
        }

        if recommended_adopt {
            options.push(RepairOption {
                kind: RepairOptionKind::RepairAndSend { adopt: false },
                label: format!("Discard all {unpaired} interrupted call(s) & send your message"),
                detail:
                    "Ignores completed uncommitted results and removes all unanswered declarations."
                        .to_owned(),
            });
        }

        options.push(RepairOption {
            kind: RepairOptionKind::RepairOnly {
                adopt: recommended_adopt,
            },
            label: "Repair only (keep draft in editor)".to_owned(),
            detail: "Repairs and saves materials without sending your message yet.".to_owned(),
        });
    } else if recommended_adopt {
        options.push(RepairOption {
            kind: RepairOptionKind::RepairOnly { adopt: true },
            label: format!("Keep {completed} completed result(s) & discard pending (Recommended)"),
            detail:
                "Adopts verified completed built-in results into Context and removes pending calls."
                    .to_owned(),
        });
        options.push(RepairOption {
            kind: RepairOptionKind::RepairOnly { adopt: false },
            label: format!("Discard all {unpaired} interrupted call(s)"),
            detail: "Removes all unanswered declarations without adopting original results."
                .to_owned(),
        });
    } else {
        options.push(RepairOption {
            kind: RepairOptionKind::RepairOnly { adopt: false },
            label: format!("Remove {unpaired} interrupted call(s) & mark repaired (Recommended)"),
            detail: "Excludes unanswered calls from future requests; preserves completed history."
                .to_owned(),
        });
    }

    options.push(RepairOption {
        kind: RepairOptionKind::Cancel,
        label: "Cancel · keep current materials".to_owned(),
        detail: "Closes this panel without editing materials or discarding your draft.".to_owned(),
    });
    options
}

pub(crate) struct RepairPanel {
    pub(super) key: Key,
    pub(super) request: BlockId,
    work: Option<WorkRef>,
    pub(crate) workspace_root: Option<PathBuf>,
    pub(crate) workspace_auto_repair: bool,
    pub(crate) pending_submit: Option<PendingRepairSubmit>,
    pub(crate) summary_headline: String,
    pub(crate) call_rows: Vec<RepairCallRow>,
    pub(crate) total_unpaired: usize,
    pub(crate) adoption_reason: Option<String>,
    pub(crate) save_error_note: Option<String>,
    pub(crate) warning_notes: Vec<String>,
    pub(crate) options: Vec<RepairOption>,
    pub(crate) selected_option: usize,
    pub(crate) show_details: bool,
    pub lines: Vec<String>,
    pub scroll: usize,
    pub plan: Option<RepairPlan>,
    pub(crate) plan_summary_line: Option<String>,
    pub busy: bool,
    pub can_adopt: bool,
    pub(crate) is_blocked: bool,
    pub(super) pending_apply_action: Option<RepairOptionKind>,
    pub(crate) guard: GuardWindow,
}

#[cfg(test)]
impl RepairPanel {
    pub(crate) fn for_test(lines: Vec<String>) -> Self {
        Self {
            key: Key {
                id: "repair-test".into(),
                generation: 0,
            },
            request: new_block_id(),
            work: None,
            workspace_root: None,
            workspace_auto_repair: false,
            pending_submit: None,
            summary_headline: String::new(),
            call_rows: Vec::new(),
            total_unpaired: 0,
            adoption_reason: None,
            save_error_note: None,
            warning_notes: Vec::new(),
            options: Vec::new(),
            selected_option: 0,
            show_details: true,
            lines,
            scroll: 0,
            plan: None,
            plan_summary_line: None,
            busy: false,
            can_adopt: true,
            is_blocked: false,
            pending_apply_action: None,
            guard: GuardWindow::new(),
        }
    }
}

mod apply;
mod inspect;
