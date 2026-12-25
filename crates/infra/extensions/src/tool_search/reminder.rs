//! Delta-only `<deferred-tools>` index emitted via `<system-reminder>`.

use super::catalog::DeferredToolCatalog;
use super::state::ActivatedToolsState;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tars_context::reminder::{
    ReminderContributor, ReminderItem, ReminderPriority, ReminderRoundContext,
    SMALL_WINDOW_TOKEN_THRESHOLD, escape_reminder_text,
};

/// Reminder kind emitted by [`DeferredToolIndexContributor`].
pub const DEFERRED_TOOLS_REMINDER_KIND: &str = "deferred-tools";

/// Internal byte cap for `<deferred-tools>` on standard context windows.
const DEFAULT_INDEX_BUDGET_BYTES: usize = 2_048;
/// Tighter internal byte cap for `<deferred-tools>` on small context windows (< 32k).
const SMALL_WINDOW_INDEX_BUDGET_BYTES: usize = 600;

const HEADER: &str = "Deferred MCP tools available on demand. Call `tool_search` with keywords, `select:<name>[,<name>...]`, or `regex:<pattern>` to activate schemas before calling:\n<deferred-tools>\n";
const FOOTER: &str = "</deferred-tools>";

#[derive(Debug, Default)]
struct ContributorState {
    last_catalog_version: Option<u64>,
    last_window_epoch: u64,
}

/// Emits a compact, budget-bounded `<deferred-tools>` index in `<system-reminder>`
/// without mutating the leading `Role::System` prefix.
///
/// Strictly delta-only: emits when deferred tools exist on the first round,
/// when [`DeferredToolCatalog::version`] changes (e.g., `tools/list_changed` or
/// newly trusted workspace MCP servers), or after full compaction.
pub struct DeferredToolIndexContributor {
    catalog: Arc<DeferredToolCatalog>,
    activated: Arc<ActivatedToolsState>,
    state: Mutex<ContributorState>,
}

impl DeferredToolIndexContributor {
    /// Construct a contributor observing `catalog` and `activated`.
    pub fn new(catalog: Arc<DeferredToolCatalog>, activated: Arc<ActivatedToolsState>) -> Self {
        Self {
            catalog,
            activated,
            state: Mutex::new(ContributorState::default()),
        }
    }
}

impl ReminderContributor for DeferredToolIndexContributor {
    fn name(&self) -> &'static str {
        DEFERRED_TOOLS_REMINDER_KIND
    }

    fn collect(&self, ctx: &ReminderRoundContext, items: &mut Vec<ReminderItem>) {
        let catalog_version = self.catalog.version();
        let should_emit = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let changed = state.last_catalog_version != Some(catalog_version)
                || ctx.post_compaction
                || ctx.window_epoch != state.last_window_epoch;
            if changed {
                state.last_catalog_version = Some(catalog_version);
                state.last_window_epoch = ctx.window_epoch;
            }
            changed
        };
        if !should_emit {
            return;
        }

        let grouped: BTreeMap<String, Vec<String>> = self
            .catalog
            .grouped_by_source()
            .into_iter()
            .filter_map(|(server, names)| {
                let remaining: Vec<String> = names
                    .into_iter()
                    .filter(|name| !self.activated.is_active(name))
                    .collect();
                (!remaining.is_empty()).then_some((server, remaining))
            })
            .collect();

        if grouped.is_empty() {
            return;
        }

        let budget_bytes = match ctx.context_window {
            Some(window) if window < SMALL_WINDOW_TOKEN_THRESHOLD => {
                SMALL_WINDOW_INDEX_BUDGET_BYTES
            }
            _ => DEFAULT_INDEX_BUDGET_BYTES,
        };
        let body = format_deferred_index(&grouped, budget_bytes);
        items.push(ReminderItem::new(
            DEFERRED_TOOLS_REMINDER_KIND,
            ReminderPriority::High,
            body,
        ));
    }
}

fn format_deferred_index(grouped: &BTreeMap<String, Vec<String>>, budget_bytes: usize) -> String {
    let mut out = String::from(HEADER);
    let body_budget = budget_bytes.saturating_sub(HEADER.len() + FOOTER.len());
    let mut used = 0usize;
    let total_servers = grouped.len();
    let mut omitted_servers = 0usize;
    let mut omitted_tools = 0usize;

    for (idx, (server, names)) in grouped.iter().enumerate() {
        let remaining_servers = total_servers - idx;
        let remaining_budget = body_budget.saturating_sub(used);
        if remaining_budget < 24 {
            omitted_servers = remaining_servers;
            omitted_tools = grouped.values().skip(idx).map(Vec::len).sum();
            break;
        }
        // Fair share across remaining servers so one huge server cannot hide others.
        let line_budget = (remaining_budget / remaining_servers).max(24);
        let line = format_server_line(server, names, line_budget);
        if used + line.len() + 1 > body_budget && idx > 0 {
            omitted_servers = remaining_servers;
            omitted_tools = grouped.values().skip(idx).map(Vec::len).sum();
            break;
        }
        out.push_str(&line);
        out.push('\n');
        used += line.len() + 1;
    }

    if omitted_servers > 0 {
        out.push_str(&format!(
            "- (+{omitted_tools} more tool(s) across {omitted_servers} server(s))\n"
        ));
    }
    out.push_str(FOOTER);
    out
}

fn format_server_line(server: &str, names: &[String], budget: usize) -> String {
    let escaped_server = escape_reminder_text(server);
    let prefix = format!("- {escaped_server}: ");
    let total = names.len();
    let mut included: Vec<String> = Vec::new();
    let mut used = prefix.len();

    for (idx, name) in names.iter().enumerate() {
        let escaped_name = escape_reminder_text(name);
        let remaining_after = total - idx - 1;
        let sep_len = if included.is_empty() { 0 } else { 2 };
        let reserve_suffix = if remaining_after > 0 {
            format!(", (+{remaining_after} more)").len()
        } else {
            0
        };
        if used + sep_len + escaped_name.len() + reserve_suffix > budget {
            let omitted = total - idx;
            return if included.is_empty() {
                format!("{prefix}(+{omitted} more)")
            } else {
                format!("{prefix}{}, (+{omitted} more)", included.join(", "))
            };
        }
        used += sep_len + escaped_name.len();
        included.push(escaped_name);
    }

    format!("{prefix}{}", included.join(", "))
}
