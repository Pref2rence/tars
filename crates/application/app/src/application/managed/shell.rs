use super::super::entry;
use super::super::types::*;
use super::ManagedSession;
use causa::kernel::{CallControl, CancellationToken};
use std::time::Duration;
use tars_execution::events::BackgroundTaskSnapshot;
use tars_execution::session::WorkRef;
use tars_tools::{BackgroundShellInfo, CommandRuntime, ExecutionGrant};

impl ManagedSession {
    /// Number of currently active `Finite` background tasks in this session.
    pub fn active_finite_background_tasks(&self) -> usize {
        self.entry
            .coordinator
            .get()
            .map_or(0, |coord| coord.active_finite_background_tasks())
    }

    /// Number of currently active background tasks (`Finite` and `Daemon`) in this session.
    pub fn active_background_tasks(&self) -> usize {
        self.entry
            .coordinator
            .get()
            .map_or(0, |coord| coord.active_background_tasks())
    }

    /// Execute one explicit user shell command (`!`) inside the session's workspace sandbox.
    ///
    /// Never falls back to unsandboxed execution: fails closed with
    /// [`ApplicationError::CommandUnavailable`] if the session has no `workspace_root`
    /// or the platform sandbox backend is unavailable. Supports cooperative
    /// cancellation (`cancel`) and `Ctrl-B` background handoff via
    /// [`Self::background_active_command`].
    pub async fn run_user_shell(
        &self,
        command: String,
        timeout_secs: Option<u64>,
        cancel: CancellationToken,
    ) -> Result<UserShellResult, ApplicationError> {
        let (definition, existing_runtime, storage, background_shells, entry_agent_id) = {
            let state = self.entry.lock();
            match state.lifecycle {
                Lifecycle::Closed => return Err(ApplicationError::Closed),
                Lifecycle::Closing => return Err(ApplicationError::Closing),
                Lifecycle::Faulted => {
                    return Err(state
                        .fault
                        .clone()
                        .or_else(|| state.error.clone())
                        .unwrap_or_else(|| {
                            ApplicationError::Faulted("session is faulted".into())
                        }));
                }
                Lifecycle::Failed => {
                    return Err(state
                        .error
                        .clone()
                        .unwrap_or(ApplicationError::InstanceGone));
                }
                Lifecycle::Opening | Lifecycle::InitializationBlocked => {
                    return Err(ApplicationError::Saving);
                }
                Lifecycle::Open => {}
            }
            if state.closing.is_some() {
                return Err(ApplicationError::Closing);
            }
            let existing = self
                .entry
                .with_root_unit(|unit| {
                    unit.engine.as_ref()?;
                    Some(
                        unit.resources
                            .as_ref()
                            .and_then(|r| r.command_runtime())
                            .or_else(|| {
                                self.entry
                                    .on_demand_command_runtime
                                    .lock()
                                    .expect("on-demand command runtime lock")
                                    .clone()
                            }),
                    )
                })
                .flatten()
                .ok_or(ApplicationError::InstanceGone)?;
            let definition = state
                .definition
                .clone()
                .ok_or(ApplicationError::InstanceGone)?;
            let storage = self
                .entry
                .store
                .as_ref()
                .map(|store| store.root().to_path_buf());
            (
                definition,
                existing,
                storage,
                self.entry.background_shells.clone(),
                self.entry.target.conversation_id.as_str().to_owned(),
            )
        };

        if command.is_empty() || command.len() > 16 * 1024 || command.contains('\0') {
            return Err(ApplicationError::CommandUnavailable(
                "command must be nonempty, at most 16 KiB and contain no NUL".into(),
            ));
        }

        let command_settings = definition.effective_command_settings().unwrap_or_default();
        if let Some(secs) = timeout_secs
            && (secs == 0 || secs > command_settings.max_timeout_secs)
        {
            return Err(ApplicationError::CommandUnavailable(format!(
                "timeout_secs must be between 1 and {}",
                command_settings.max_timeout_secs
            )));
        }

        let Some(workspace_root) = definition.workspace_root.as_deref() else {
            return Err(ApplicationError::CommandUnavailable(
                "user shell execution requires a workspace_root".into(),
            ));
        };

        let runtime = match existing_runtime {
            Some(rt) => rt,
            None => {
                #[cfg(test)]
                let injected_sandbox = self.entry.coordinator.get().and_then(|coord| {
                    coord
                        .host
                        .command_sandbox
                        .lock()
                        .expect("test command sandbox")
                        .take()
                });
                let shared_sandbox = self
                    .entry
                    .coordinator
                    .get()
                    .and_then(|coord| coord.host.shared_sandbox.clone());
                #[cfg(test)]
                let bound = match injected_sandbox {
                    Some(sandbox) => CommandRuntime::bind_with_sandbox(
                        workspace_root,
                        command_settings,
                        sandbox,
                        storage,
                    ),
                    None => match shared_sandbox {
                        Some(sandbox) => CommandRuntime::bind_with_shared_sandbox(
                            workspace_root,
                            command_settings,
                            sandbox,
                            storage,
                        ),
                        None => CommandRuntime::bind(workspace_root, command_settings, storage),
                    },
                };
                #[cfg(not(test))]
                let bound = match shared_sandbox {
                    Some(sandbox) => CommandRuntime::bind_with_shared_sandbox(
                        workspace_root,
                        command_settings,
                        sandbox,
                        storage,
                    ),
                    None => CommandRuntime::bind(workspace_root, command_settings, storage),
                };
                let bound =
                    bound.map_err(|err| ApplicationError::CommandUnavailable(err.to_string()))?;
                if let Some(reason) = bound.unavailable_platform() {
                    return Err(ApplicationError::CommandUnavailable(reason));
                }
                if !bound.sandbox_status().is_available() {
                    return Err(ApplicationError::CommandUnavailable(
                        bound.sandbox_status().to_string(),
                    ));
                }
                let mut slot = self
                    .entry
                    .on_demand_command_runtime
                    .lock()
                    .expect("on-demand command runtime lock");
                slot.get_or_insert_with(|| bound).clone()
            }
        };

        let params = tars_tools::parameters::CommandParams {
            command: command.clone(),
            workdir: None,
            timeout_secs,
            outside_sandbox: None,
            justification: None,
            background: None,
        };
        let prepared = runtime
            .check(&params)
            .map_err(ApplicationError::CommandUnavailable)?;

        let deadline =
            timeout_secs.map(|secs| std::time::Instant::now() + Duration::from_secs(secs));
        let control = CallControl::new(cancel, deadline);
        let Some(permit) = runtime.acquire(&control).await else {
            let cancelled = control.is_cancelled();
            return Ok(UserShellResult {
                command,
                exit_code: None,
                signal: None,
                output: String::new(),
                truncated: false,
                omitted_bytes: 0,
                wall_time_ms: 0,
                sandboxed: !prepared.outside_sandbox,
                cancelled,
                timed_out: !cancelled,
                background_command_id: None,
            });
        };

        let handoff = tars_tools::CommandHandoffContext {
            registry: background_shells,
            owner_agent_id: entry_agent_id,
            is_user_shell: true,
        };
        let exec = runtime
            .run(
                &prepared,
                ExecutionGrant::default(),
                permit,
                &control,
                definition.tool_limits.max_output_bytes,
                Some(handoff),
            )
            .await;

        match exec.status {
            causa::kernel::ToolResultStatus::Rejected | causa::kernel::ToolResultStatus::Failed => {
                let err = exec.content["error"]
                    .as_str()
                    .unwrap_or("command execution failed")
                    .to_owned();
                Err(ApplicationError::CommandUnavailable(err))
            }
            causa::kernel::ToolResultStatus::Succeeded
            | causa::kernel::ToolResultStatus::Cancelled
            | causa::kernel::ToolResultStatus::TimedOut => {
                if exec.content.get("status").and_then(|v| v.as_str()) == Some("backgrounded") {
                    return Ok(UserShellResult {
                        command,
                        exit_code: None,
                        signal: None,
                        output: String::new(),
                        truncated: false,
                        omitted_bytes: 0,
                        wall_time_ms: 0,
                        sandboxed: exec.content["sandboxed"]
                            .as_bool()
                            .unwrap_or(!prepared.outside_sandbox),
                        cancelled: false,
                        timed_out: false,
                        background_command_id: exec.content["command_id"]
                            .as_str()
                            .map(str::to_owned),
                    });
                }
                let exit_code = exec.content["exit_code"]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok());
                let signal = exec.content["signal"]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok());
                let output = exec.content["output"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let truncated = exec.content["truncated"].as_bool().unwrap_or(false);
                let omitted_bytes = exec.content["omitted_bytes"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(0);
                let wall_time_ms = exec.content["wall_time_ms"].as_u64().unwrap_or(0);
                Ok(UserShellResult {
                    command,
                    exit_code,
                    signal,
                    output,
                    truncated,
                    omitted_bytes,
                    wall_time_ms,
                    sandboxed: !prepared.outside_sandbox,
                    cancelled: exec.status == causa::kernel::ToolResultStatus::Cancelled,
                    timed_out: exec.status == causa::kernel::ToolResultStatus::TimedOut,
                    background_command_id: None,
                })
            }
            _ => Err(ApplicationError::CommandUnavailable(
                "unexpected command execution status".into(),
            )),
        }
    }

    /// Move the currently active foreground `run_command` or `!` shell command to the background (`Ctrl-B`).
    ///
    /// Returns `Ok(Some(command_id))` when an active foreground command was handed off,
    /// or `Ok(None)` when no foreground command is currently running.
    pub fn background_active_command(&self) -> Result<Option<String>, ApplicationError> {
        let (runtime, registry) = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing || state.closing.is_some() {
                return Err(ApplicationError::Closing);
            }
            let runtime = self
                .entry
                .with_root_unit(|unit| {
                    unit.engine.as_ref()?;
                    Some(
                        unit.resources
                            .as_ref()
                            .and_then(|r| r.command_runtime())
                            .or_else(|| {
                                self.entry
                                    .on_demand_command_runtime
                                    .lock()
                                    .expect("on-demand command runtime lock")
                                    .clone()
                            }),
                    )
                })
                .flatten()
                .ok_or(ApplicationError::InstanceGone)?;
            (runtime, self.entry.background_shells.clone())
        };
        let Some(runtime) = runtime else {
            return Ok(None);
        };
        runtime
            .trigger_background_handoff(&registry)
            .map_err(ApplicationError::BackgroundCommand)
    }

    /// Snapshot all tracked background shell commands in this session.
    pub fn list_background_shells(&self) -> Result<Vec<BackgroundShellInfo>, ApplicationError> {
        let state = self.entry.lock();
        if state.lifecycle == Lifecycle::Closed {
            return Err(ApplicationError::Closed);
        }
        if !self
            .entry
            .with_root_unit(|unit| unit.engine.is_some())
            .unwrap_or(false)
        {
            return Err(ApplicationError::InstanceGone);
        }
        Ok(self.entry.background_shells.list())
    }

    /// Terminate one running background shell command and return its final status.
    pub async fn stop_background_shell(
        &self,
        command_id: &str,
    ) -> Result<BackgroundShellInfo, ApplicationError> {
        let registry = {
            let state = self.entry.lock();
            if state.lifecycle == Lifecycle::Closed {
                return Err(ApplicationError::Closed);
            }
            if state.lifecycle == Lifecycle::Closing || state.closing.is_some() {
                return Err(ApplicationError::Closing);
            }
            if !self
                .entry
                .with_root_unit(|unit| unit.engine.is_some())
                .unwrap_or(false)
            {
                return Err(ApplicationError::InstanceGone);
            }
            self.entry.background_shells.clone()
        };
        registry
            .stop(command_id, None)
            .await
            .map_err(|err| match err {
                tars_tools::background_shell::StopShellError::Unknown(id) => {
                    ApplicationError::UnknownBackgroundCommand(id)
                }
                tars_tools::background_shell::StopShellError::StoppedBeforeCompletion(..) => {
                    ApplicationError::BackgroundCommand(
                        "stop interrupted before command termination completed".into(),
                    )
                }
            })
    }

    /// Return a deterministic snapshot of all registered background tasks in this session.
    pub fn background_task_snapshot(&self) -> Vec<BackgroundTaskSnapshot> {
        self.entry
            .coordinator
            .get()
            .map_or_else(Vec::new, |coord| coord.background_task_snapshot())
    }

    /// Suspend until all active `Finite` background tasks in this session have settled.
    pub async fn wait_background_tasks_settled(&self) {
        if let Some(coord) = self.entry.coordinator.get() {
            coord.wait_background_tasks_settled().await;
        }
    }

    /// Cooperatively cancel any active root work and all active child/background operations,
    /// suppressing pending idle wakeups to prevent zombie turns.
    pub fn cancel_all_active(&self) {
        let (handle, active, coord_cancel) = {
            let _entry_state = self.entry.lock();
            let handle = self.entry.root_handle();
            let active = self.entry.root_active_work();
            let coord_cancel = self
                .entry
                .coordinator
                .get()
                .map(|coord| (coord, coord.collect_cancel_all_active()));
            (handle, active, coord_cancel)
        };
        if let (Some(handle), Some(work)) = (handle, active) {
            let _ = handle.cancel(&work);
        }
        if let Some((coord, (tokens, suppress_ids))) = coord_cancel {
            coord.apply_cancel_all_active(tokens, suppress_ids);
        }
    }

    /// Return `true` if root execution, any finite background task, active child operation,
    /// in-flight admission, or eligible idle wakeup is still active (as opposed to only
    /// persistence/saving remaining).
    pub fn has_active_execution(&self) -> bool {
        let entry_state = self.entry.lock();
        self.entry
            .coordinator
            .get()
            .is_some_and(|coord| coord.has_active_execution_with_entry(&entry_state))
    }

    /// Wait with zero polling until root execution, persistence, all `Finite` background
    /// tasks, child saves/outboxes, in-flight admissions, and eligible idle wakeups settle.
    ///
    /// Returns the last active root [`WorkRef`] observed during this wait (including an
    /// active root work already running when `wait_settled` was called, and any reactive
    /// wakeup work submitted while settling), or `None` if root was already idle and no
    /// reactive wakeup occurred.
    pub async fn wait_settled(&self) -> Result<Option<WorkRef>, ApplicationError> {
        let (start_seq, had_initial_active) = {
            let entry_state = self.entry.lock();
            (
                entry_state.root_work_seq,
                self.entry.root_active_work().is_some(),
            )
        };
        self.wait_settled_with(|entry_state| {
            if entry_state.root_work_seq > start_seq || had_initial_active {
                entry_state.last_root_work.clone()
            } else {
                None
            }
        })
        .await
    }

    /// Wait with zero polling until all root/child execution and persistence settle,
    /// returning the final root [`WorkRef`] if a new reactive wakeup occurred after `baseline`.
    ///
    /// Unlike [`Self::wait_settled`], this compares against `baseline` so a reactive wakeup
    /// that started and finished before `wait_settled_after` was polled is never missed.
    pub async fn wait_settled_after(
        &self,
        baseline: &WorkRef,
    ) -> Result<Option<WorkRef>, ApplicationError> {
        self.wait_settled_with(|entry_state| {
            entry_state
                .last_root_work
                .as_ref()
                .filter(|w| *w != baseline)
                .cloned()
        })
        .await
    }

    async fn wait_settled_with(
        &self,
        mut pick_result: impl FnMut(&entry::State) -> Option<WorkRef>,
    ) -> Result<Option<WorkRef>, ApplicationError> {
        let coord = self.entry.coordinator.get();
        loop {
            let entry_changed = self.entry.changed.notified();
            tokio::pin!(entry_changed);
            entry_changed.as_mut().enable();

            let coord_changed = coord.map(|c| c.state_changed.notified());
            tokio::pin!(coord_changed);
            if let Some(fut) = coord_changed.as_mut().as_pin_mut() {
                fut.enable();
            }

            {
                let entry_state = self.entry.lock();
                if let Some(error) = &entry_state.fault {
                    return Err(error.clone());
                }
                if let SaveStatus::SaveBlocked { error, .. } = &entry_state.save {
                    return Err(ApplicationError::SaveBlocked(error.clone()));
                }
                let root_settled = entry_state.pending.is_none() && !entry_state.save_requested;
                let coord_settled = match coord {
                    Some(c) => c.check_settled_with_entry(&entry_state)?,
                    None => true,
                };
                if matches!(
                    entry_state.lifecycle,
                    Lifecycle::Closed | Lifecycle::Closing
                ) || (root_settled && coord_settled)
                {
                    return Ok(pick_result(&entry_state));
                }
            }

            match coord_changed.as_pin_mut() {
                Some(coord_notified) => {
                    tokio::select! {
                        _ = entry_changed => {}
                        _ = coord_notified => {}
                    }
                }
                None => entry_changed.await,
            }
        }
    }
}
