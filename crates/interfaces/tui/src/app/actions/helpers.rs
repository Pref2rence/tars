use super::super::state::Entry;
use crate::input;

pub(super) fn resolve_child_agent_name(entry: &mut Entry, agent_id: &str) -> String {
    if let Some(name) = entry.known_agent_names.get(agent_id) {
        return name.clone();
    }
    let resolved = entry
        .session
        .as_ref()
        .and_then(|session| session.agent_snapshot(agent_id))
        .map(|snap| crate::transcript::display_single_line(&snap.name))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            let short = agent_id.get(..8).unwrap_or(agent_id);
            crate::transcript::display_single_line(short)
        });
    entry
        .known_agent_names
        .insert(agent_id.to_owned(), resolved.clone());
    resolved
}

pub(super) fn repair_action_hint(error: &tars_app::application::ApplicationError) -> &'static str {
    if matches!(error, tars_app::application::ApplicationError::Repair(_)) {
        " — press F7 or run /repair"
    } else {
        ""
    }
}

pub(super) fn retained_input_notice(error: &tars_app::application::ApplicationError) -> String {
    match error {
        tars_app::application::ApplicationError::Repair(
            tars_app::application::RepairError::Materials(diag),
        ) if diag.unpaired_count > 0 => format!(
            "Input retained: {} interrupted tool call(s) need repair — press F7 or run /repair",
            diag.unpaired_count
        ),
        tars_app::application::ApplicationError::Repair(
            tars_app::application::RepairError::Materials(diag),
        ) => format!(
            "Input retained: {} material issue(s) need repair — press F7 or run /repair",
            diag.issue_count
        ),
        tars_app::application::ApplicationError::Repair(_) => {
            format!("Input retained: {error} — press F7 or run /repair")
        }
        _ => format!("Input retained: {error}"),
    }
}

pub(super) fn upsert_child_agent_progress(
    entry: &mut Entry,
    agent_id: &str,
    operation_id: &str,
    status_label: Option<String>,
    now: std::time::Instant,
) {
    let name = resolve_child_agent_name(entry, agent_id);
    if let Some(existing) = entry
        .child_progress
        .iter_mut()
        .find(|child| child.agent_id == agent_id)
    {
        existing.name = name;
        let op_changed = existing.operation_id != operation_id;
        if op_changed {
            existing.operation_id = operation_id.to_owned();
            existing.started_at = now;
        }
        if let Some(label) = status_label {
            existing.status_label = label;
        } else if op_changed {
            existing.status_label = "Running".to_owned();
        }
    } else {
        entry
            .child_progress
            .push(super::super::state::ChildAgentLiveState {
                agent_id: agent_id.to_owned(),
                name,
                operation_id: operation_id.to_owned(),
                status_label: status_label.unwrap_or_else(|| "Running".to_owned()),
                started_at: now,
            });
    }
}

pub(super) fn child_progress_label(
    update: &tars_execution::session::ProgressUpdate,
) -> Option<String> {
    use tars_execution::session::{ProgressUpdate, ToolPhase};
    let raw = match update {
        ProgressUpdate::ModelStarted | ProgressUpdate::Reasoning { .. } => "Thinking".to_owned(),
        ProgressUpdate::Text { .. } => "Generating".to_owned(),
        ProgressUpdate::ModelOutputReady => "Processing".to_owned(),
        ProgressUpdate::ServerToolDelta {
            tool_name,
            status,
            detail,
            ..
        } => {
            if *status == "completed" {
                "Processing".to_owned()
            } else if tool_name.contains("search") {
                match detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(query) => format!("Searching web ({query})"),
                    None => "Searching web".to_owned(),
                }
            } else {
                format!("Running {}", tool_name.trim())
            }
        }
        ProgressUpdate::RoundCompleted(_) | ProgressUpdate::ToolCallDelta { .. } => return None,
        ProgressUpdate::Compaction(_) => "Compacting".to_owned(),
        ProgressUpdate::Tool(call) => match call.phase {
            ToolPhase::Waiting | ToolPhase::Running => {
                let verb = if call.phase == ToolPhase::Waiting {
                    "Waiting"
                } else {
                    "Running"
                };
                let parsed_args =
                    serde_json::from_str::<serde_json::Value>(&call.arguments_summary).ok();
                let (title, target) = crate::transcript::friendly_tool_title_and_target(
                    &call.tool_name,
                    parsed_args.as_ref(),
                    Some(&call.arguments_summary),
                    None,
                );
                match target {
                    Some(target) if !target.is_empty() => format!("{verb} {title} ({target})"),
                    _ => format!("{verb} {title}"),
                }
            }
            _ => "Processing".to_owned(),
        },
    };
    let sanitized = crate::transcript::display_single_line(&raw);
    (!sanitized.is_empty()).then_some(sanitized)
}

pub(super) fn drain_session_events(entry: &mut Entry, now: std::time::Instant) -> bool {
    const MAX_SESSION_EVENTS_PER_TICK: usize = 64;
    let Some(mut rx) = entry.session_events_rx.take() else {
        return false;
    };
    let mut dirty = false;
    let mut closed = false;
    for _ in 0..MAX_SESSION_EVENTS_PER_TICK {
        match rx.try_recv() {
            Ok(ev) => {
                use tars_execution::events::{OperationStatus, SessionEvent};
                match ev.as_ref() {
                    SessionEvent::AgentRegistered { agent_id, name, .. } => {
                        if agent_id != entry.id() {
                            let clean = crate::transcript::display_single_line(name);
                            entry
                                .known_agent_names
                                .insert(agent_id.clone(), clean.clone());
                            if let Some(child) = entry
                                .child_progress
                                .iter_mut()
                                .find(|c| c.agent_id == *agent_id)
                            {
                                child.name = clean;
                            }
                        }
                        if let Some(session) = &entry.session {
                            entry.active_bg_count = session.active_background_tasks();
                        }
                    }
                    SessionEvent::BackgroundTaskChanged { .. }
                    | SessionEvent::InboxEventChanged { .. }
                    | SessionEvent::SessionLifecycleChanged { .. } => {
                        if let Some(session) = &entry.session {
                            entry.active_bg_count = session.active_background_tasks();
                        }
                    }
                    SessionEvent::OperationStateChanged {
                        target_agent_id,
                        operation_id,
                        status,
                        ..
                    } => {
                        if let Some(session) = &entry.session {
                            entry.active_bg_count = session.active_background_tasks();
                        }
                        if target_agent_id == entry.id()
                            && entry
                                .work
                                .as_ref()
                                .is_none_or(|w| w.turn_id.0 != *operation_id)
                        {
                            if *status == OperationStatus::Running {
                                entry.execution = "Running (background wakeup)".into();
                                entry.turn_started_at.get_or_insert(now);
                            } else if status.is_terminal() {
                                entry.execution = match status {
                                    OperationStatus::Completed => {
                                        "Completed (background wakeup)".into()
                                    }
                                    other => format!("Background wakeup: {other}"),
                                };
                                entry.turn_started_at = None;
                                entry.requested_material_version = None;
                            }
                        } else if target_agent_id != entry.id() {
                            if status.is_terminal() {
                                entry.child_progress.retain(|child| {
                                    !(child.agent_id == *target_agent_id
                                        && (child.operation_id == *operation_id
                                            || child.operation_id.is_empty()))
                                });
                            } else {
                                let label = if *status == OperationStatus::Creating {
                                    Some("Starting".to_owned())
                                } else {
                                    entry
                                        .child_progress
                                        .iter()
                                        .find(|c| {
                                            c.agent_id == *target_agent_id
                                                && c.operation_id == *operation_id
                                        })
                                        .map(|c| c.status_label.clone())
                                        .or_else(|| Some("Running".to_owned()))
                                };
                                upsert_child_agent_progress(
                                    entry,
                                    target_agent_id,
                                    operation_id,
                                    label,
                                    now,
                                );
                            }
                        }
                        if entry.viewed_agent_id.as_deref() == Some(target_agent_id.as_str()) {
                            entry.viewed_agent_dirty = true;
                        }
                    }
                    SessionEvent::AutoWakeupLimitReached {
                        agent_id,
                        max_auto_wakeups,
                        ..
                    } => {
                        if agent_id == entry.id() {
                            entry.notice = format!(
                                "Auto-wakeup limit ({max_auto_wakeups}) reached; remaining notifications queued for next turn"
                            );
                        } else {
                            entry.notice = format!(
                                "Agent {} reached auto-wakeup limit ({max_auto_wakeups}); remaining notifications queued",
                                tars_governance::escape_untrusted_text(agent_id)
                            );
                        }
                    }
                    SessionEvent::AgentProgress {
                        agent_id,
                        operation_id,
                        progress,
                        ..
                    } => {
                        if agent_id != entry.id() {
                            let already_idle = entry
                                .session
                                .as_ref()
                                .and_then(|s| s.agent_snapshot(agent_id))
                                .is_some_and(|snap| snap.active_operation_id.is_none());
                            if !already_idle {
                                let label = child_progress_label(&progress.update);
                                upsert_child_agent_progress(
                                    entry,
                                    agent_id,
                                    operation_id,
                                    label,
                                    now,
                                );
                            }
                        }
                    }
                }
                dirty = true;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                if let Some(session) = &entry.session {
                    entry.active_bg_count = session.active_background_tasks();
                    let agents = session.list_agents();
                    for snap in &agents {
                        if snap.agent_id != entry.id() {
                            entry.known_agent_names.insert(
                                snap.agent_id.clone(),
                                crate::transcript::display_single_line(&snap.name),
                            );
                        }
                    }
                    entry.child_progress.retain(|child| {
                        agents.iter().any(|snap| {
                            snap.agent_id == child.agent_id && snap.active_operation_id.is_some()
                        })
                    });
                    for snap in agents {
                        if snap.agent_id != entry.id()
                            && let Some(op_id) = snap.active_operation_id
                            && !entry
                                .child_progress
                                .iter()
                                .any(|child| child.agent_id == snap.agent_id)
                        {
                            entry
                                .child_progress
                                .push(super::super::state::ChildAgentLiveState {
                                    agent_id: snap.agent_id,
                                    name: crate::transcript::display_single_line(&snap.name),
                                    operation_id: op_id,
                                    status_label: "Running".to_owned(),
                                    started_at: now,
                                });
                        }
                    }
                    if entry.execution == "Running (background wakeup)"
                        && session.status().active_work.is_none()
                        && session
                            .agent_snapshot(entry.id())
                            .is_none_or(|snap| snap.active_operation_id.is_none())
                    {
                        entry.execution = "Completed (background wakeup)".into();
                        entry.turn_started_at = None;
                        entry.requested_material_version = None;
                    }
                    if let Some(agent_id) = entry.viewed_agent_id.as_deref() {
                        entry.viewed_agent_label =
                            session.agent_snapshot(agent_id).map(|snap| snap.name);
                        entry.viewed_agent_dirty = true;
                    }
                }
                dirty = true;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => {
                closed = true;
                break;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
        }
    }
    if !closed {
        entry.session_events_rx = Some(rx);
    }
    dirty
}

pub(super) fn init_prompt(writable: bool) -> String {
    let base = "\
Inspect this workspace and prepare a concise, accurate `AGENTS.md` for future coding agents working in this repository.

First explore the workspace using your available read-only tools:
1. Build, test, lint, and formatting commands (check manifest/config files such as `Cargo.toml`, `package.json`, `Makefile`, CI workflows, etc.).
2. Architecture and directory/module layout (crates, packages, key entry points, and layer boundaries).
3. Important coding conventions, safety/error-handling rules, and test patterns.
4. Existing `AGENTS.md` (if present at the workspace root).";

    if writable {
        format!(
            "{base}\n\n\
Then create `AGENTS.md` at the workspace root (or update it if it already exists, preserving any existing user rules and verified constraints). Keep it factual, concise, and grounded only in files you directly observed."
        )
    } else {
        format!(
            "{base}\n\n\
Note: File write/edit tools are disabled in this session. Do not attempt to modify files; instead, output a concise, ready-to-save `AGENTS.md` draft directly in your response, grounded only in files you directly observed."
        )
    }
}

pub(super) fn sanitize_export_filename_segment(raw: &str) -> String {
    let mut slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    while slug.ends_with('_') {
        slug.pop();
    }
    if slug.is_empty() {
        "agent".to_owned()
    } else {
        slug
    }
}

pub(super) enum CopyTarget {
    LastReply,
    CodeBlock(Option<usize>),
    SessionId,
}

pub(super) fn collect_assistant_replies_from_blocks(
    blocks: &[causa::kernel::ContextBlock],
) -> Vec<String> {
    let mut replies = Vec::new();
    for block in blocks {
        if let Some(source) = block.meta().source.as_deref()
            && tars_kernel::sources::is_synthetic_user_source(source)
        {
            continue;
        }
        let causa::kernel::BlockContent::Message {
            role: causa::kernel::Role::Assistant,
            parts,
        } = block.content()
        else {
            continue;
        };
        let mut buf = String::new();
        let mut seen_media = false;
        for part in parts {
            match part {
                causa::kernel::ContentPart::Text(text) => {
                    if seen_media
                        && !buf.is_empty()
                        && !buf.ends_with('\n')
                        && !text.0.starts_with('\n')
                    {
                        buf.push('\n');
                    }
                    seen_media = false;
                    buf.push_str(&text.0);
                }
                causa::kernel::ContentPart::Media(_) => {
                    seen_media = true;
                }
                causa::kernel::ContentPart::Sealed(_) => {}
            }
        }
        if !buf.trim().is_empty() {
            replies.push(buf);
        }
    }
    replies
}

pub(super) fn is_assistant_role_header(header: &str) -> bool {
    let clean = header.trim().trim_start_matches('●').trim();
    if clean.eq_ignore_ascii_case("assistant") || clean.eq_ignore_ascii_case("model") {
        return true;
    }
    if clean.is_empty()
        || clean.eq_ignore_ascii_case("system")
        || clean.eq_ignore_ascii_case("user")
        || clean.starts_with("Context summary")
        || crate::transcript::is_prelude_notice_text(clean)
        || clean.starts_with("Skill")
        || clean.starts_with("Task notification")
        || clean.starts_with("System reminder")
    {
        return false;
    }
    true
}

pub(super) fn collect_assistant_replies_from_transcript(
    transcript: &crate::transcript::Transcript,
) -> Vec<String> {
    use crate::transcript::TranscriptSegment;
    let segments = &transcript.segments;
    let mut replies = Vec::new();
    let mut idx = 0;
    while idx < segments.len() {
        let (header_is_assistant, clean_empty) = match &segments[idx] {
            TranscriptSegment::AssistantHeader => (true, true),
            TranscriptSegment::RoleHeader(header) => (
                is_assistant_role_header(header),
                header.trim().trim_start_matches('●').trim().is_empty(),
            ),
            _ => {
                idx += 1;
                continue;
            }
        };
        idx += 1;
        let mut buf = String::new();
        let mut saw_markdown = false;
        while idx < segments.len() {
            match &segments[idx] {
                TranscriptSegment::MarkdownBody(body) => {
                    saw_markdown = true;
                    if !buf.is_empty() && !buf.ends_with('\n') && !body.starts_with('\n') {
                        buf.push('\n');
                    }
                    buf.push_str(body);
                    idx += 1;
                }
                TranscriptSegment::PlainBody(body) => {
                    if !buf.is_empty() && !buf.ends_with('\n') && !body.starts_with('\n') {
                        buf.push('\n');
                    }
                    buf.push_str(body);
                    idx += 1;
                }
                _ => break,
            }
        }
        if (header_is_assistant || (clean_empty && saw_markdown)) && !buf.trim().is_empty() {
            replies.push(buf);
        }
    }
    replies
}

pub(super) fn extract_fenced_code_blocks(markdown: &str) -> Vec<(Option<String>, String)> {
    use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(markdown, options);
    let mut blocks = Vec::new();
    let mut active: Option<(Option<String>, String)> = None;
    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let lang = info
                    .split_whitespace()
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(crate::transcript::display_single_line);
                active = Some((lang, String::new()));
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                active = None;
            }
            Event::Text(text) => {
                if let Some((_, buf)) = &mut active {
                    buf.push_str(&text);
                }
            }
            Event::Html(html) => {
                if let Some((_, buf)) = &mut active {
                    buf.push_str(&html);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((_, buf)) = &mut active {
                    buf.push('\n');
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, raw)) = active.take() {
                    let code = raw
                        .strip_suffix("\r\n")
                        .or_else(|| raw.strip_suffix('\n'))
                        .unwrap_or(&raw)
                        .to_owned();
                    blocks.push((lang, code));
                }
            }
            _ => {}
        }
    }
    blocks
}

pub(super) fn is_completion_notice(notice: &str) -> bool {
    notice.starts_with("Commands: ")
        || notice.starts_with("Paths: ")
        || notice.starts_with("Profiles: ")
        || notice.starts_with("Models: ")
        || notice.starts_with("Image: ")
        || notice.starts_with("Copy: ")
        || notice.starts_with("Effort: ")
        || notice.starts_with("Thinking: ")
        || notice.starts_with("Notify: ")
        || notice.starts_with("Theme: ")
        || notice.starts_with("Mode: ")
        || notice.starts_with("Auto-compact: ")
        || notice.starts_with("Rules: ")
        || notice.starts_with("Agents: ")
        || notice.starts_with("Sessions: ")
        || notice.starts_with("Subcommands: ")
        || notice.starts_with("Usage: ")
        || notice.starts_with("Open a session ")
        || notice.starts_with("No saved sessions")
        || notice.starts_with("No matching ")
        || notice.starts_with("No workspace ")
        || notice.starts_with("Invalid workspace ")
}

pub(super) fn apply_completion_result(target: &mut String, result: input::CompleteResult) {
    match result {
        input::CompleteResult::None => {}
        input::CompleteResult::Modified { notice } => {
            if let Some(notice) = notice {
                *target = notice;
            } else if is_completion_notice(target) {
                target.clear();
            }
        }
        input::CompleteResult::Notice(notice) => {
            *target = notice;
        }
    }
}

pub(super) fn scroll_match_into_view(entry: &mut Entry, viewport_height: usize, match_row: usize) {
    let height = viewport_height.max(1);
    let viewport = entry.viewport(height);
    let visible_rows = height.saturating_sub(viewport.reserved).max(1);
    let view_end = viewport.start.saturating_add(visible_rows);
    if match_row < viewport.start || match_row >= view_end {
        let target = match_row.saturating_sub(visible_rows / 3).min(viewport.end);
        entry.scroll = (target < viewport.end).then_some(target);
        if entry.scroll.is_none() {
            entry.has_unread_output = false;
        }
        entry.scroll_anchor = None;
    }
}

pub(crate) fn workspaces_match(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

pub(super) fn workspaces_opt_match(
    a: Option<&std::path::Path>,
    b: Option<&std::path::Path>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(pa), Some(pb)) => workspaces_match(pa, pb),
        _ => false,
    }
}

pub(super) fn sanitize_prompt_history_text(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned: String = normalized
        .chars()
        .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let max_bytes = tars_app::application::MAX_PROMPT_HISTORY_BYTES;
    if trimmed.len() <= max_bytes {
        return Some(trimmed.to_owned());
    }
    let mut end = max_bytes;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = trimmed[..end].trim();
    (!truncated.is_empty()).then(|| truncated.to_owned())
}

pub(super) fn seed_entry_input_history(
    entry: &mut Entry,
    cache: &[tars_app::application::PromptHistoryItem],
) {
    let seeded: Vec<String> = cache
        .iter()
        .filter(|item| item.matches_workspace)
        .take(super::super::state::MAX_INPUT_HISTORY)
        .map(|item| item.prompt_text.clone())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let local = std::mem::take(&mut entry.input_history);
    let local_set: std::collections::HashSet<&str> = local.iter().map(String::as_str).collect();
    let mut merged = Vec::with_capacity(
        (seeded.len() + local.len()).min(super::super::state::MAX_INPUT_HISTORY),
    );
    for item in seeded {
        if !local_set.contains(item.as_str())
            && merged.last().map(String::as_str) != Some(item.as_str())
        {
            merged.push(item);
        }
    }
    for item in local {
        if merged.last().map(String::as_str) != Some(item.as_str()) {
            merged.push(item);
        }
    }
    if merged.len() > super::super::state::MAX_INPUT_HISTORY {
        let drop_count = merged.len() - super::super::state::MAX_INPUT_HISTORY;
        merged.drain(..drop_count);
    }
    entry.input_history = merged;
}
