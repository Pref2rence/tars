use super::super::{
    App, Panel,
    jobs::{self, Message},
    state::Key,
};
use super::{
    AutoRepairCheckOutcome, PendingRepairSubmit, RepairOptionKind, RepairPanel, build_detail_lines,
    build_options, build_plan_detail_lines, build_plan_summary_line, format_call_row,
    warning_total_lines,
};
use crate::text::{CONFIRM_GUARD_WINDOW, GuardWindow};
use causa::{kernel::BlockId, runtime::new_block_id};
use tars_app::application::{AutoRepairEligibility, RepairInspection, RepairMode, RepairPlan};

impl App {
    /// Handle a blocked `NeedsRepair` submission: either auto-repair safely in background
    /// and re-submit, or open the guided 1-step confirmation panel carrying the prompt.
    pub(in super::super) fn begin_submit_repair(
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
            jobs::JobKind::Repair(request),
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
                let result = jobs::blocking(move || {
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

    pub(in super::super) fn show_repair(&mut self) {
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
            jobs::JobKind::Repair(request),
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
                let result = jobs::blocking(move || {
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

    pub(super) fn repair_panel(&mut self, key: &Key, request: BlockId) -> Option<&mut RepairPanel> {
        match self.panel.as_mut() {
            Some(Panel::Repair(panel)) if panel.key == *key && panel.request == request => {
                Some(panel)
            }
            _ => None,
        }
    }

    pub(super) fn repair_job_finished(&mut self, key: &Key, request: BlockId) {
        if let Some(entry) = self.entry_mut(key)
            && entry.repair_job == Some(request)
        {
            entry.repair_job = None;
        }
    }

    pub(super) fn populate_panel_from_inspection(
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

    pub(in super::super) fn repair_auto_checked(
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

    pub(in super::super) fn repair_inspected(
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

    pub(super) fn prepare_repair(&mut self, mode: RepairMode) {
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
            jobs::JobKind::Repair(request),
            async move {
                let result = jobs::blocking(move || {
                    session.plan_repair(mode).map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
                Message::RepairPlanned(key, request, result)
            },
        );
    }

    pub(in super::super) fn repair_planned(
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
}
