use super::{
    App, Panel,
    jobs::{Message, save_label},
    state::{CONFIRM_GUARD_WINDOW, GuardWindow, Key, QueuedPrompt},
};
use causa::{kernel::BlockId, runtime::new_block_id};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use std::path::PathBuf;
use tars_core::{
    application::{
        AutoRepairEligibility, RepairInspection, RepairMode, RepairPlan, RepairWarningKind,
        RepairWriteWarning, SaveStatus, UnpairedDeclarationPreview,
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

fn warning_hint(warning: &RepairWriteWarning) -> String {
    format!("  {}", warning.advice())
}

/// Aggregate lines per warning kind; `suffix` closes each line ("." or ":").
fn warning_total_lines(total: usize, external: usize, command: usize, suffix: &str) -> Vec<String> {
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

fn format_call_row(call: &UnpairedDeclarationPreview) -> RepairCallRow {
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

fn build_detail_lines(inspection: &RepairInspection, save_error: Option<&str>) -> Vec<String> {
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

fn build_plan_detail_lines(plan: &RepairPlan) -> Vec<String> {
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

fn build_plan_summary_line(plan: &RepairPlan) -> String {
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

fn build_options(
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

impl App {
    /// Handle a blocked `NeedsRepair` submission: either auto-repair safely in background
    /// and re-submit, or open the guided 1-step confirmation panel carrying the prompt.
    pub(super) fn begin_submit_repair(
        &mut self,
        index: usize,
        prompt_text: String,
        clear_editor_on_submit: bool,
    ) {
        if !self.capacity() {
            return;
        }
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        if entry.repair_job.is_some() {
            return;
        }
        let Some(session) = entry.session.clone() else {
            return;
        };
        let key = entry.key.clone();
        let work = entry.work.clone();
        let workspace_root = entry.workspace_root.clone();
        let host = self.host.clone();
        let request = new_block_id();
        entry.repair_job = Some(request);
        entry.pending_repair_submit = Some((
            request,
            PendingRepairSubmit {
                text: prompt_text,
                clear_editor_on_submit,
            },
        ));
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Repair(request),
            async move {
                let save_error = session
                    .wait_saved()
                    .await
                    .err()
                    .map(|error| error.to_string());
                let ws_auto = if let Some(ws) = workspace_root.as_deref() {
                    host.is_workspace_auto_repair_enabled(ws)
                        .await
                        .unwrap_or(false)
                } else {
                    false
                };
                let work_for_inspect = work.clone();
                let session_for_inspect = session.clone();
                let result = super::jobs::blocking(move || {
                    let inspection = session_for_inspect
                        .inspect_repair(work_for_inspect.as_ref())
                        .map_err(|error| error.to_string())?;
                    if let Some(adopt) = inspection.auto_repair.auto_mode(ws_auto) {
                        let plan = session_for_inspect
                            .plan_auto_repair(work_for_inspect.as_ref(), ws_auto)
                            .map_err(|error| error.to_string())?;
                        return Ok(AutoRepairCheckOutcome {
                            inspection,
                            workspace_auto_repair: ws_auto,
                            auto_apply: plan.is_some(),
                            plan,
                            save_error,
                            plan_error: if adopt && work_for_inspect.is_none() {
                                Some("Original work handle is unavailable".to_owned())
                            } else {
                                None
                            },
                        });
                    }
                    let (plan, plan_error) = if !inspection.diagnosis.is_ready()
                        && inspection.auto_repair != AutoRepairEligibility::Blocked
                    {
                        let can_adopt = inspection.original.as_ref().is_some_and(|o| {
                            o.available && o.adoption_error.is_none() && o.completed_count > 0
                        });
                        let mode = match (can_adopt, work_for_inspect.as_ref()) {
                            (true, Some(w)) => RepairMode::AdoptOriginal(w.clone()),
                            _ => RepairMode::RemoveUnpaired,
                        };
                        match session_for_inspect.plan_repair(mode) {
                            Ok(p) => (Some(p), None),
                            Err(e) => (None, Some(e.to_string())),
                        }
                    } else {
                        (None, None)
                    };
                    Ok(AutoRepairCheckOutcome {
                        inspection,
                        workspace_auto_repair: ws_auto,
                        auto_apply: false,
                        plan,
                        save_error,
                        plan_error,
                    })
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                Message::RepairAutoChecked(key, request, result)
            },
        );
    }

    pub(super) fn show_repair(&mut self) {
        if !self.capacity() {
            return;
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if let Some(active_req) = entry.repair_job {
            if !matches!(self.panel, Some(Panel::Repair(_))) {
                let pending_submit = entry
                    .pending_repair_submit
                    .take()
                    .filter(|(id, _)| *id == active_req)
                    .map(|(_, s)| s);
                self.panel = Some(Panel::Repair(Box::new(RepairPanel {
                    key: entry.key.clone(),
                    request: active_req,
                    work: entry.work.clone(),
                    workspace_root: entry.workspace_root.clone(),
                    workspace_auto_repair: false,
                    pending_submit,
                    summary_headline: "Inspecting interrupted calls…".into(),
                    call_rows: Vec::new(),
                    total_unpaired: 0,
                    adoption_reason: None,
                    save_error_note: None,
                    warning_notes: Vec::new(),
                    options: Vec::new(),
                    selected_option: 0,
                    show_details: false,
                    lines: vec![
                        "Waiting for the current work to settle and save. This does not cancel it."
                            .into(),
                    ],
                    scroll: 0,
                    plan: None,
                    plan_summary_line: None,
                    busy: true,
                    can_adopt: true,
                    is_blocked: false,
                    pending_apply_action: None,
                    guard: GuardWindow::new(),
                })));
                return;
            }
            self.notice =
                "This session already has a material inspection or repair in progress".into();
            return;
        }
        let Some(session) = entry.session.clone() else {
            self.notice = "Open this session before inspecting its materials".into();
            return;
        };
        let key = entry.key.clone();
        let work = entry.work.clone();
        let workspace_root = entry.workspace_root.clone();
        let host = self.host.clone();
        let request = new_block_id();
        entry.repair_job = Some(request);
        self.panel = Some(Panel::Repair(Box::new(RepairPanel {
            key: key.clone(),
            request,
            work: work.clone(),
            workspace_root: workspace_root.clone(),
            workspace_auto_repair: false,
            pending_submit: None,
            summary_headline: "Inspecting interrupted calls…".into(),
            call_rows: Vec::new(),
            total_unpaired: 0,
            adoption_reason: None,
            save_error_note: None,
            warning_notes: Vec::new(),
            options: Vec::new(),
            selected_option: 0,
            show_details: false,
            lines: vec![
                "Waiting for the current work to settle and save. This does not cancel it.".into(),
            ],
            scroll: 0,
            plan: None,
            plan_summary_line: None,
            busy: true,
            can_adopt: true,
            is_blocked: false,
            pending_apply_action: None,
            guard: GuardWindow::new(),
        })));
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Repair(request),
            async move {
                let save_error = session
                    .wait_saved()
                    .await
                    .err()
                    .map(|error| error.to_string());
                let ws_auto = if let Some(ws) = workspace_root.as_deref() {
                    host.is_workspace_auto_repair_enabled(ws)
                        .await
                        .unwrap_or(false)
                } else {
                    false
                };
                let result = super::jobs::blocking(move || {
                    session
                        .inspect_repair(work.as_ref())
                        .map(|inspection| (inspection, save_error, ws_auto))
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                Message::RepairInspected(key, request, result)
            },
        );
    }

    fn repair_panel(&mut self, key: &Key, request: BlockId) -> Option<&mut RepairPanel> {
        match self.panel.as_mut() {
            Some(Panel::Repair(panel)) if panel.key == *key && panel.request == request => {
                Some(panel)
            }
            _ => None,
        }
    }

    fn repair_job_finished(&mut self, key: &Key, request: BlockId) {
        if let Some(entry) = self.entry_mut(key)
            && entry.repair_job == Some(request)
        {
            entry.repair_job = None;
        }
    }

    fn populate_panel_from_inspection(
        panel: &mut RepairPanel,
        inspection: RepairInspection,
        save_error: Option<String>,
        workspace_auto_repair: bool,
    ) {
        panel.guard.disarm();
        panel.busy = false;
        panel.plan = None;
        panel.plan_summary_line = None;
        panel.scroll = 0;
        panel.workspace_auto_repair = workspace_auto_repair;
        let can_adopt = inspection
            .original
            .as_ref()
            .is_some_and(|original| original.adoption_error.is_none());
        panel.can_adopt = can_adopt;
        panel.is_blocked = inspection.auto_repair == AutoRepairEligibility::Blocked;
        panel.total_unpaired = inspection.diagnosis.unpaired_count;
        panel.call_rows = inspection
            .unpaired_calls
            .iter()
            .map(format_call_row)
            .collect();
        panel.save_error_note = save_error
            .as_deref()
            .map(|error| format!("Save/lifecycle needs attention before applying: {error}"));
        panel.adoption_reason = inspection
            .original
            .as_ref()
            .and_then(|o| o.adoption_error.as_ref())
            .map(|_| {
                "Partial results from spawn_agent or MCP cannot be safely re-attached; removing unanswered calls lets you continue.".to_owned()
            });
        panel.warning_notes = inspection
            .original
            .as_ref()
            .map(|orig| {
                let mut notes = Vec::new();
                for result in &orig.results {
                    if let Some(w) = &result.write_warning {
                        notes.push(w.advice());
                    }
                }
                notes.extend(warning_total_lines(
                    orig.write_warnings_count,
                    orig.external_warnings_count,
                    orig.command_warnings_count,
                    ".",
                ));
                notes
            })
            .unwrap_or_default();

        if inspection.diagnosis.is_ready() {
            panel.summary_headline = format!(
                "{} blocks · 0 unpaired declarations · {} thinking block(s) · ready",
                inspection.diagnosis.block_count, inspection.thinking_block_count
            );
        } else {
            panel.summary_headline = format!(
                "{} unpaired declarations · {} thinking block(s) preserved until repair",
                inspection.diagnosis.unpaired_count, inspection.thinking_block_count
            );
        }
        panel.options = build_options(
            &inspection,
            panel.pending_submit.is_some(),
            panel.workspace_root.is_some(),
            workspace_auto_repair,
        );
        panel.selected_option = 0;
        panel.lines = build_detail_lines(&inspection, save_error.as_deref());
    }

    pub(super) fn repair_auto_checked(
        &mut self,
        key: Key,
        request: BlockId,
        result: Result<AutoRepairCheckOutcome, String>,
    ) {
        self.repair_job_finished(&key, request);
        let pending_submit = self.entry_mut(&key).and_then(|entry| {
            entry
                .pending_repair_submit
                .take()
                .filter(|(id, _)| *id == request)
                .map(|(_, submit)| submit)
        });

        let open_panel = self.repair_panel(&key, request).is_some();
        match result {
            Err(error) => {
                if let Some(panel) = self.repair_panel(&key, request) {
                    panel.guard.disarm();
                    panel.busy = false;
                    panel.lines = vec![
                        format!("Inspection unavailable: {error}"),
                        "No materials were changed. Esc returns to your draft.".into(),
                    ];
                    panel.summary_headline = format!("Inspection unavailable: {error}");
                } else if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = format!(
                        "Input retained: inspection failed ({error}) — press F7 or run /repair"
                    );
                }
            }
            Ok(outcome) if !open_panel && outcome.auto_apply => {
                if let Some(plan) = outcome.plan {
                    let adopt = matches!(plan.mode(), RepairMode::AdoptOriginal(_));
                    self.start_apply_repair_job(
                        key,
                        plan,
                        RepairOptionKind::RepairAndSend { adopt },
                        pending_submit,
                    );
                }
            }
            Ok(outcome) => {
                let AutoRepairCheckOutcome {
                    inspection,
                    workspace_auto_repair,
                    plan,
                    save_error,
                    plan_error,
                    ..
                } = outcome;
                let now = self.clock.now();
                let workspace_root = self
                    .entries
                    .iter()
                    .find(|e| e.key == key)
                    .and_then(|e| e.workspace_root.clone());
                let work = self
                    .entries
                    .iter()
                    .find(|e| e.key == key)
                    .and_then(|e| e.work.clone());
                let mut panel = if let Some(existing) = self.repair_panel(&key, request) {
                    // Populate the in-place panel the user opened with F7 while checking.
                    if existing.pending_submit.is_none() {
                        existing.pending_submit = pending_submit;
                    }
                    Self::populate_panel_from_inspection(
                        existing,
                        inspection,
                        save_error,
                        workspace_auto_repair,
                    );
                    if let Some(plan) = plan {
                        Self::attach_planned_candidate(existing, plan, now);
                        self.dirty = true;
                    } else if let Some(err) = plan_error {
                        existing.plan_summary_line = Some(format!("Cannot prepare: {err}"));
                    }
                    return;
                } else {
                    RepairPanel {
                        key: key.clone(),
                        request,
                        work,
                        workspace_root,
                        workspace_auto_repair,
                        pending_submit,
                        summary_headline: String::new(),
                        call_rows: Vec::new(),
                        total_unpaired: 0,
                        adoption_reason: None,
                        save_error_note: None,
                        warning_notes: Vec::new(),
                        options: Vec::new(),
                        selected_option: 0,
                        show_details: false,
                        lines: Vec::new(),
                        scroll: 0,
                        plan: None,
                        plan_summary_line: None,
                        busy: false,
                        can_adopt: false,
                        is_blocked: false,
                        pending_apply_action: None,
                        guard: GuardWindow::new(),
                    }
                };
                Self::populate_panel_from_inspection(
                    &mut panel,
                    inspection,
                    save_error,
                    workspace_auto_repair,
                );
                if let Some(plan) = plan {
                    Self::attach_planned_candidate(&mut panel, plan, now);
                } else if let Some(err) = plan_error {
                    panel.plan_summary_line = Some(format!("Cannot prepare: {err}"));
                }
                self.panel = Some(Panel::Repair(Box::new(panel)));
                self.dirty = true;
            }
        }
    }

    pub(super) fn repair_inspected(
        &mut self,
        key: Key,
        request: BlockId,
        result: Result<(RepairInspection, Option<String>, bool), String>,
    ) {
        self.repair_job_finished(&key, request);
        let Some(panel) = self.repair_panel(&key, request) else {
            return;
        };
        match result {
            Err(error) => {
                panel.guard.disarm();
                panel.busy = false;
                panel.can_adopt = false;
                panel.summary_headline = format!("Inspection unavailable: {error}");
                panel.lines = vec![
                    format!("Inspection unavailable: {error}"),
                    "No materials were changed. Esc returns to your draft.".into(),
                ];
            }
            Ok((inspection, save_error, workspace_auto_repair)) => {
                let default_mode = (!inspection.diagnosis.is_ready()
                    && inspection.auto_repair != AutoRepairEligibility::Blocked)
                    .then(|| {
                        let can_adopt = inspection.original.as_ref().is_some_and(|o| {
                            o.available && o.adoption_error.is_none() && o.completed_count > 0
                        });
                        if can_adopt && let Some(w) = &panel.work {
                            RepairMode::AdoptOriginal(w.clone())
                        } else {
                            RepairMode::RemoveUnpaired
                        }
                    });
                Self::populate_panel_from_inspection(
                    panel,
                    inspection,
                    save_error,
                    workspace_auto_repair,
                );
                if let Some(mode) = default_mode {
                    self.prepare_repair(mode);
                }
            }
        }
    }

    fn attach_planned_candidate(
        panel: &mut RepairPanel,
        plan: RepairPlan,
        now: std::time::Instant,
    ) {
        panel.guard.arm(now, CONFIRM_GUARD_WINDOW);
        let summary = plan.summary();
        panel.plan_summary_line = Some(build_plan_summary_line(&plan));
        let mut warn_notes = warning_total_lines(
            summary.write_warnings_count,
            summary.external_warnings_count,
            summary.command_warnings_count,
            ":",
        );
        for warning in &summary.write_warnings {
            warn_notes.push(warning.advice());
        }
        if !warn_notes.is_empty() {
            panel.warning_notes = warn_notes;
        }
        panel.lines = build_plan_detail_lines(&plan);
        panel.plan = Some(plan);
    }

    fn prepare_repair(&mut self, mode: RepairMode) {
        if !self.capacity() {
            return;
        }
        let Some(Panel::Repair(panel)) = self.panel.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == panel.key) else {
            return;
        };
        if entry.repair_job.is_some() {
            return;
        }
        let Some(session) = entry.session.clone() else {
            return;
        };
        panel.plan = None;
        panel.plan_summary_line = Some("Preparing repair preview…".into());
        panel.guard.disarm();
        panel.busy = true;
        panel.request = new_block_id();
        entry.repair_job = Some(panel.request);
        panel.scroll = 0;
        panel.lines =
            vec!["Preparing a local candidate; original results remain unclaimed.".into()];
        let key = panel.key.clone();
        let request = panel.request;
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Repair(request),
            async move {
                let result = super::jobs::blocking(move || {
                    session.plan_repair(mode).map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                Message::RepairPlanned(key, request, result)
            },
        );
    }

    pub(super) fn repair_planned(
        &mut self,
        key: Key,
        request: BlockId,
        result: Result<RepairPlan, String>,
    ) {
        self.repair_job_finished(&key, request);
        let now = self.clock.now();
        let is_ok = result.is_ok();
        let Some(panel) = self.repair_panel(&key, request) else {
            return;
        };
        panel.busy = false;
        match result {
            Err(error) => {
                panel.guard.disarm();
                panel.plan_summary_line = Some(format!("Cannot prepare this repair: {error}"));
                panel.lines = vec![
                    format!("Cannot prepare this repair: {error}"),
                    "No materials were changed. F7 refreshes the actual state.".into(),
                ];
            }
            Ok(plan) => {
                Self::attach_planned_candidate(panel, plan, now);
            }
        }
        if is_ok {
            self.dirty = true;
        }
    }

    fn apply_repair_action(&mut self, action: RepairOptionKind) {
        if !self.capacity() {
            return;
        }
        let Some(Panel::Repair(panel)) = self.panel.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        let Some(plan) = panel.plan.take() else {
            return;
        };
        let key = panel.key.clone();
        let pending_submit = panel.pending_submit.take();
        panel.guard.disarm();
        panel.busy = true;
        panel.pending_apply_action = Some(action.clone());
        panel.plan_summary_line = Some("Applying repair and waiting for persistence…".into());
        panel.lines =
            vec!["Applying the preview and waiting for saving. Your draft is retained.".into()];
        panel.scroll = 0;
        let request = panel.request;
        self.start_apply_repair_with_request(key, request, plan, action, pending_submit);
    }

    fn start_apply_repair_job(
        &mut self,
        key: Key,
        plan: RepairPlan,
        action: RepairOptionKind,
        pending_submit: Option<PendingRepairSubmit>,
    ) {
        if !self.capacity() {
            return;
        }
        let request = new_block_id();
        self.start_apply_repair_with_request(key, request, plan, action, pending_submit);
    }

    fn start_apply_repair_with_request(
        &mut self,
        key: Key,
        request: BlockId,
        plan: RepairPlan,
        action: RepairOptionKind,
        pending_submit: Option<PendingRepairSubmit>,
    ) {
        let now = self.clock.now();
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) else {
            return;
        };
        let Some(session) = entry.session.clone() else {
            return;
        };
        let workspace_root = entry.workspace_root.clone();
        let host = self.host.clone();
        let enable_workspace = matches!(action, RepairOptionKind::AlwaysWorkspaceAndSend { .. });
        entry.set_busy("repairing materials", now);
        entry.repair_job = Some(request);
        if let Some(pending) = pending_submit {
            entry.pending_repair_submit = Some((request, pending));
        }
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Repair(request),
            async move {
                let applying = session.clone();
                let applied = super::jobs::blocking(move || {
                    applying
                        .apply_repair(&plan)
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                let did_apply = applied.is_ok();
                let result = match applied {
                    Ok(_) => session
                        .wait_saved()
                        .await
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error),
                };
                if result.is_ok()
                    && enable_workspace
                    && let Some(ws) = workspace_root
                {
                    let _ = host.set_workspace_auto_repair(&ws, true).await;
                }
                Message::RepairApplied(key, request, did_apply, result)
            },
        );
    }

    pub(super) fn repair_applied(
        &mut self,
        key: Key,
        request: BlockId,
        applied: bool,
        result: Result<SaveStatus, String>,
    ) {
        self.repair_job_finished(&key, request);
        let pending_submit = self.entry_mut(&key).and_then(|entry| {
            entry
                .pending_repair_submit
                .take()
                .filter(|(id, _)| *id == request)
                .map(|(_, submit)| submit)
        });

        let panel_action = self
            .repair_panel(&key, request)
            .and_then(|panel| panel.pending_apply_action.take());
        let had_panel = self.repair_panel(&key, request).is_some();
        let sends_pending = if had_panel {
            panel_action
                .as_ref()
                .is_some_and(RepairOptionKind::sends_pending)
        } else {
            pending_submit.is_some()
        };

        let message = match &result {
            Ok(save) => format!(
                "Repair applied; {}. Original work unchanged. Esc returns to your draft; send it explicitly to start new work.",
                save_label(save)
            ),
            Err(error) if applied => format!(
                "Materials repaired, saving needs attention: {error}. Ctrl-R retries the same save; Ctrl-E exports current Context."
            ),
            Err(error) => {
                format!("Repair rejected; materials unchanged: {error}. F7 prepares a fresh view.")
            }
        };

        let entry_idx = self.entries.iter().position(|e| e.key == key);
        let has_draft = entry_idx
            .and_then(|idx| self.entries.get(idx))
            .is_some_and(super::state::Entry::has_draft);

        if let Some(entry) = self.entry_mut(&key) {
            if entry.busy == Some("repairing materials") {
                entry.clear_busy();
            }
            entry.notice = message.clone();
        }

        if result.is_ok() {
            if sends_pending
                && let Some(idx) = entry_idx
                && let Some(pending) = pending_submit
            {
                if had_panel {
                    self.panel = None;
                }
                let images = self
                    .entries
                    .get_mut(idx)
                    .map(|e| std::mem::take(&mut e.pending_images))
                    .unwrap_or_default();
                let prompt = QueuedPrompt::new(pending.text, images);
                match self.submit_prompt_at(idx, prompt, pending.clear_editor_on_submit) {
                    Ok(()) => {
                        if let Some(entry) = self.entries.get_mut(idx) {
                            entry.queue_paused = false;
                        }
                        self.refresh_viewport_height();
                    }
                    Err((err, returned)) => {
                        if let Some(entry) = self.entries.get_mut(idx) {
                            entry.pending_images = returned.images;
                            if let Some(reason) = err {
                                entry.notice = format!("Repaired, but could not send: {reason}");
                            }
                        }
                    }
                }
                return;
            }
            if had_panel && has_draft {
                self.panel = None;
                if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = message;
                }
                self.refresh_viewport_height();
                return;
            }
        }

        if let Some(panel) = self.repair_panel(&key, request) {
            panel.guard.disarm();
            panel.busy = false;
            panel.options.clear();
            panel.call_rows.clear();
            panel.summary_headline = message.clone();
            panel.plan_summary_line = None;
            panel.lines = vec![message];
            if result.is_err()
                && let Some(pending) = pending_submit
            {
                panel.pending_submit = Some(pending);
            }
        }
    }

    pub(super) fn workspace_auto_repair_updated(
        &mut self,
        key: Key,
        request: BlockId,
        enabled: bool,
        result: Result<(), String>,
    ) {
        self.repair_job_finished(&key, request);
        match result {
            Ok(()) => {
                let status = if enabled {
                    "Workspace auto-repair enabled for this workspace"
                } else {
                    "Workspace auto-repair disabled; future side-effect interrupts will confirm"
                };
                if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = status.into();
                }
                if let Some(panel) = self.repair_panel(&key, request) {
                    panel.busy = false;
                    panel.workspace_auto_repair = enabled;
                }
            }
            Err(err) => {
                if let Some(entry) = self.entry_mut(&key) {
                    entry.notice = format!("Failed to update workspace auto-repair setting: {err}");
                }
                if let Some(panel) = self.repair_panel(&key, request) {
                    panel.busy = false;
                }
            }
        }
    }

    fn toggle_workspace_auto_repair(&mut self, enable: bool) {
        let Some(Panel::Repair(panel)) = self.panel.as_mut() else {
            return;
        };
        if panel.busy {
            return;
        }
        let Some(workspace_root) = panel.workspace_root.clone() else {
            return;
        };
        let Some(entry) = self.entries.iter_mut().find(|e| e.key == panel.key) else {
            return;
        };
        if entry.repair_job.is_some() {
            return;
        }
        panel.busy = true;
        panel.request = new_block_id();
        entry.repair_job = Some(panel.request);
        let key = panel.key.clone();
        let request = panel.request;
        let host = self.host.clone();
        self.spawn_job(
            Some(key.clone()),
            super::jobs::JobKind::Repair(request),
            async move {
                let result = host
                    .set_workspace_auto_repair(&workspace_root, enable)
                    .await
                    .map_err(|e| e.to_string());
                Message::WorkspaceAutoRepairUpdated(key, request, enable, result)
            },
        );
    }

    fn select_repair_option(&mut self, index: usize) {
        let mode_needed = {
            let Some(Panel::Repair(panel)) = self.panel.as_mut() else {
                return;
            };
            if index >= panel.options.len() {
                return;
            }
            panel.selected_option = index;
            let wanted_adopt = panel.options[index].kind.adopt();
            match wanted_adopt {
                Some(adopt) => {
                    let current_adopt = panel
                        .plan
                        .as_ref()
                        .map(|p| matches!(p.mode(), RepairMode::AdoptOriginal(_)));
                    if current_adopt != Some(adopt) {
                        if adopt {
                            panel.work.clone().map(RepairMode::AdoptOriginal)
                        } else {
                            Some(RepairMode::RemoveUnpaired)
                        }
                    } else {
                        None
                    }
                }
                None => None,
            }
        };
        if let Some(mode) = mode_needed {
            self.prepare_repair(mode);
        }
    }

    pub(super) fn repair_key(&mut self, key: KeyEvent) {
        if self.is_repair_guarded() {
            if key.code == KeyCode::Esc {
                self.panel = None;
                return;
            }
            if let Some(Panel::Repair(panel)) = &mut self.panel {
                scroll_repair(panel, key.code, self.view_width);
            }
            return;
        }

        if key.code == KeyCode::Esc {
            self.panel = None;
            return;
        }
        if key.code == KeyCode::F(4) && key.kind == KeyEventKind::Press {
            self.panel = None;
            if !self.entries.is_empty() {
                self.selected = (self.selected + 1) % self.entries.len();
            }
            return;
        }
        if key.kind == KeyEventKind::Press {
            if key.code == KeyCode::F(7) {
                self.show_repair();
                return;
            }
            if crate::input::control(key, 'r') {
                self.panel = None;
                self.retry();
                return;
            }
            if crate::input::control(key, 'e') {
                self.panel = None;
                self.export();
                return;
            }
            if key.code == KeyCode::Char('d')
                && let Some(Panel::Repair(panel)) = &mut self.panel
            {
                panel.show_details = !panel.show_details;
                panel.scroll = 0;
                return;
            }
            if key.code == KeyCode::Char('u')
                && let Some(Panel::Repair(panel)) = &self.panel
                && panel.workspace_auto_repair
                && panel.workspace_root.is_some()
            {
                self.toggle_workspace_auto_repair(false);
                return;
            }
            if key.code == KeyCode::Char('w')
                && let Some(Panel::Repair(panel)) = &self.panel
                && let Some(idx) = panel
                    .options
                    .iter()
                    .position(|o| matches!(o.kind, RepairOptionKind::AlwaysWorkspaceAndSend { .. }))
            {
                self.select_repair_option(idx);
                if let Some(Panel::Repair(panel)) = &self.panel
                    && panel.plan.is_some()
                {
                    let kind = panel.options[idx].kind.clone();
                    self.apply_repair_action(kind);
                }
                return;
            }
            if key.code == KeyCode::Enter {
                enum EnterPlan {
                    Apply(RepairOptionKind),
                    Prepare(RepairMode),
                    Close,
                    Noop,
                }
                let next = match &self.panel {
                    Some(Panel::Repair(panel)) => {
                        if let Some(opt) = panel.options.get(panel.selected_option) {
                            match &opt.kind {
                                RepairOptionKind::Cancel => EnterPlan::Close,
                                kind => {
                                    let want_adopt = kind.adopt().unwrap_or(false);
                                    let matches_plan = panel.plan.as_ref().is_some_and(|p| {
                                        matches!(p.mode(), RepairMode::AdoptOriginal(_))
                                            == want_adopt
                                    });
                                    if matches_plan {
                                        EnterPlan::Apply(kind.clone())
                                    } else if want_adopt {
                                        if let Some(work) = &panel.work {
                                            EnterPlan::Prepare(RepairMode::AdoptOriginal(
                                                work.clone(),
                                            ))
                                        } else {
                                            EnterPlan::Prepare(RepairMode::RemoveUnpaired)
                                        }
                                    } else {
                                        EnterPlan::Prepare(RepairMode::RemoveUnpaired)
                                    }
                                }
                            }
                        } else if panel.plan.is_some() {
                            EnterPlan::Apply(RepairOptionKind::RepairOnly {
                                adopt: panel.can_adopt,
                            })
                        } else {
                            EnterPlan::Noop
                        }
                    }
                    _ => EnterPlan::Noop,
                };
                match next {
                    EnterPlan::Close => self.panel = None,
                    EnterPlan::Prepare(mode) => self.prepare_repair(mode),
                    EnterPlan::Apply(kind) => self.apply_repair_action(kind),
                    EnterPlan::Noop => {}
                }
                return;
            }
            if key.code == KeyCode::Char('r') {
                if let Some(Panel::Repair(panel)) = &mut self.panel
                    && let Some(idx) = panel
                        .options
                        .iter()
                        .position(|o| o.kind.adopt() == Some(false))
                {
                    panel.selected_option = idx;
                }
                self.prepare_repair(RepairMode::RemoveUnpaired);
                return;
            }
            if key.code == KeyCode::Char('a') {
                let target_work = match &mut self.panel {
                    Some(Panel::Repair(panel)) if panel.can_adopt => {
                        if let Some(idx) = panel
                            .options
                            .iter()
                            .position(|o| o.kind.adopt() == Some(true))
                        {
                            panel.selected_option = idx;
                        }
                        panel.work.clone()
                    }
                    _ => None,
                };
                if let Some(work) = target_work {
                    self.prepare_repair(RepairMode::AdoptOriginal(work));
                }
                return;
            }
            if matches!(key.code, KeyCode::Up | KeyCode::Down)
                && let Some(Panel::Repair(panel)) = &self.panel
                && !panel.show_details
                && !panel.options.is_empty()
            {
                let len = panel.options.len();
                let next = match key.code {
                    KeyCode::Up => {
                        if panel.selected_option == 0 {
                            len - 1
                        } else {
                            panel.selected_option - 1
                        }
                    }
                    KeyCode::Down => (panel.selected_option + 1) % len,
                    _ => panel.selected_option,
                };
                self.select_repair_option(next);
                return;
            }
        }
        if let Some(Panel::Repair(panel)) = &mut self.panel {
            scroll_repair(panel, key.code, self.view_width);
        }
    }
}

fn scroll_repair(panel: &mut RepairPanel, code: KeyCode, view_width: u16) {
    let max = crate::transcript::detail_rows(&panel.lines, view_width)
        .count()
        .saturating_sub(1);
    match code {
        KeyCode::Down => panel.scroll = panel.scroll.saturating_add(1).min(max),
        KeyCode::PageDown => panel.scroll = panel.scroll.saturating_add(5).min(max),
        KeyCode::Up => panel.scroll = panel.scroll.saturating_sub(1),
        KeyCode::PageUp => panel.scroll = panel.scroll.saturating_sub(5),
        _ => {}
    }
}
