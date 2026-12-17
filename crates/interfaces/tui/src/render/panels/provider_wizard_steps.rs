use crate::app::layout::truncate_spans_display_width;
use crate::app::{
    App,
    provider::{ModelFetchStatus, ProviderWizardState, ProviderWizardStep},
};
use crate::text::display_single_line;
use crate::theme::{SPINNER_FRAMES, Theme};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};

use super::provider_wizard::{
    active_slot_is_default_effort, active_slot_is_effort, render_default_effort_line,
    render_effort_chips_line,
};

pub(super) fn render_model_steps(
    frame: &mut Frame<'_>,
    app: &App,
    wizard: &ProviderWizardState,
    area: Rect,
    compact: bool,
    theme: &Theme,
) {
    match wizard.step {
        ProviderWizardStep::SelectModels => {
            let ultra_compact = area.height < 10;
            let header_rows = if ultra_compact { 2u16 } else { 3u16 };
            let error_rows = if wizard.error.is_empty()
                && !matches!(wizard.model_fetch_status, ModelFetchStatus::Failed(_))
            {
                0u16
            } else if ultra_compact {
                1u16
            } else {
                2u16
            };
            let hint_rows = if compact || ultra_compact { 1u16 } else { 2u16 };
            let rows = Layout::vertical([
                Constraint::Length(header_rows),
                Constraint::Min(1),
                Constraint::Length(error_rows),
                Constraint::Length(hint_rows),
            ])
            .split(area);

            let profile_label = display_single_line(&wizard.profile_name);
            let spinner = SPINNER_FRAMES[(app.spinner_tick as usize) % SPINNER_FRAMES.len()];
            let status_span = match &wizard.model_fetch_status {
                ModelFetchStatus::Idle => Span::styled(
                    format!(" · {} selected", wizard.selected_models.len()),
                    Style::default().fg(theme.muted),
                ),
                ModelFetchStatus::Fetching => Span::styled(
                    format!(" · {spinner} Fetching models…"),
                    Style::default().fg(theme.accent),
                ),
                ModelFetchStatus::Loaded => Span::styled(
                    format!(
                        " · {} found · {} selected",
                        wizard.fetched_models.len(),
                        wizard.selected_models.len()
                    ),
                    Style::default().fg(theme.muted),
                ),
                ModelFetchStatus::Failed(_) => Span::styled(
                    " · /models unavailable (manual fallback)",
                    Style::default().fg(theme.warn),
                ),
            };
            let query_escaped = display_single_line(&wizard.model_query);
            let mut header_lines = vec![Line::from(vec![
                Span::styled(
                    format!("Select models · {profile_label} (3/4)"),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                status_span,
            ])];
            header_lines.push(Line::from(vec![
                Span::styled("Filter: /", Style::default().fg(theme.muted)),
                Span::raw(format!("{query_escaped}▏")),
            ]));
            frame.render_widget(Paragraph::new(header_lines), rows[0]);

            let candidates = wizard.visible_model_candidates();
            if candidates.is_empty() {
                let empty_msg = match &wizard.model_fetch_status {
                    ModelFetchStatus::Fetching => {
                        format!("{spinner} Fetching models… (or type a model ID)")
                    }
                    _ => "No matching models. Type a model ID to use it, or Ctrl-R to retry."
                        .to_owned(),
                };
                frame.render_widget(
                    Paragraph::new(empty_msg)
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(theme.muted)),
                    rows[1],
                );
            } else {
                let max_item_width = usize::from(rows[1].width).saturating_sub(2);
                let items: Vec<ListItem<'_>> = candidates
                    .iter()
                    .map(|candidate| {
                        let escaped_id = display_single_line(&candidate.id);
                        if candidate.is_custom_entry {
                            let spans = truncate_spans_display_width(
                                vec![Span::styled(
                                    format!("+ Use custom model \"{escaped_id}\""),
                                    Style::default().fg(theme.accent),
                                )],
                                max_item_width,
                                theme,
                            );
                            return ListItem::new(Line::from(spans));
                        }
                        let checked = wizard.selected_models.iter().any(|m| m == &candidate.id);
                        let mark = if checked { "[x]" } else { "[ ]" };
                        let is_default = wizard
                            .selected_models
                            .first()
                            .is_some_and(|m| m == &candidate.id);
                        let default_badge = if is_default { " (default)" } else { "" };
                        let mut spans =
                            vec![Span::raw(format!("{mark} {escaped_id}{default_badge}"))];
                        if !compact {
                            let display = candidate
                                .display_name
                                .as_deref()
                                .map(display_single_line)
                                .filter(|name| !name.is_empty() && name != &escaped_id);
                            let owner = candidate
                                .owned_by
                                .as_deref()
                                .map(display_single_line)
                                .filter(|own| !own.is_empty());
                            let ctx = candidate
                                .context_window
                                .filter(|&w| w > 0)
                                .map(|w| format!("{} ctx", crate::app::history::window_label(w)));
                            let mut parts = Vec::with_capacity(3);
                            if let Some(d) = display {
                                parts.push(d);
                            }
                            if let Some(o) = owner {
                                parts.push(o);
                            }
                            if let Some(c) = ctx {
                                parts.push(c);
                            }
                            if !parts.is_empty() {
                                spans.push(Span::styled(
                                    format!("  {}", parts.join(" · ")),
                                    Style::default().fg(theme.muted),
                                ));
                            }
                        }
                        ListItem::new(Line::from(truncate_spans_display_width(
                            spans,
                            max_item_width,
                            theme,
                        )))
                    })
                    .collect();
                let mut state = ListState::default()
                    .with_selected(Some(wizard.model_cursor.min(items.len() - 1)));
                frame.render_stateful_widget(
                    List::new(items).highlight_symbol("❯ ").highlight_style(
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    rows[1],
                    &mut state,
                );
            }

            if error_rows > 0 {
                let err_text = if !wizard.error.is_empty() {
                    display_single_line(&wizard.error)
                } else if let ModelFetchStatus::Failed(err) = &wizard.model_fetch_status {
                    format!(
                        "Model discovery failed: {} (type model ID or Ctrl-R to retry)",
                        display_single_line(err)
                    )
                } else {
                    String::new()
                };
                frame.render_widget(
                    Paragraph::new(err_text)
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(theme.warn)),
                    rows[2],
                );
            }

            let hint = if wizard.saving {
                "Saving configuration and 0600 credentials..."
            } else if compact {
                "↑↓ · Space [x] · Enter next · Ctrl-R retry · Esc back"
            } else {
                "↑↓ select · Space toggle [x] · Type to filter/custom · Ctrl-R retry · Enter next · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint)
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.muted)),
                rows[3],
            );
        }
        ProviderWizardStep::ConfigureModels => {
            let ultra_compact = area.height < 10;
            let header_rows = if ultra_compact { 1u16 } else { 2u16 };
            let status_message = if !wizard.error.is_empty() {
                Some((wizard.error.as_str(), theme.warn))
            } else if !wizard.notice.is_empty() {
                Some((wizard.notice.as_str(), theme.accent))
            } else {
                None
            };
            let status_rows = if status_message.is_some() { 1u16 } else { 0u16 };
            let hint_rows = if compact || ultra_compact { 1u16 } else { 2u16 };
            let rows = Layout::vertical([
                Constraint::Length(header_rows),
                Constraint::Min(1),
                Constraint::Length(status_rows),
                Constraint::Length(hint_rows),
            ])
            .split(area);

            let profile_label = display_single_line(&wizard.profile_name);
            let mut header_lines = vec![Line::from(vec![
                Span::styled(
                    format!("Configure models · {profile_label} (4/4)"),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" · {} selected", wizard.pending_models.len()),
                    Style::default().fg(theme.muted),
                ),
            ])];
            if !ultra_compact {
                header_lines.push(Line::styled(
                    "Set max_output_tokens, context_window, thinking efforts, and default effort per model",
                    Style::default().fg(theme.muted),
                ));
            }
            frame.render_widget(Paragraph::new(header_lines), rows[0]);

            let body_area = rows[1];
            let max_item_width = usize::from(body_area.width);
            let model_count = wizard.pending_models.len();
            let slots_per_model = crate::app::provider::MODEL_CONFIG_SLOT_COUNT;
            let total_fields = model_count * slots_per_model;
            if total_fields > 0 {
                let cursor = wizard.model_config_cursor.min(total_fields - 1);
                let active_model_idx = cursor / slots_per_model;
                let active_slot = cursor % slots_per_model;
                let effort_cursor = wizard.effort_cursor.min(4);
                let is_anthropic = wizard.provider == tars_kernel::definition::Provider::Anthropic;

                let active_card_lines = if body_area.height >= 5 {
                    5usize
                } else if body_area.height >= 2 {
                    2usize
                } else {
                    1usize
                };

                // Accordion: only the active model expands when >= 2 models are selected;
                // sibling models collapse to 1-line summaries and center around the active card.
                let body_height = usize::from(body_area.height);
                let (start_idx, end_idx) = if model_count == 1 {
                    (0usize, 1usize)
                } else {
                    let sibling_slots = body_height.saturating_sub(active_card_lines);
                    let mut above = (sibling_slots / 2).min(active_model_idx);
                    let below = (sibling_slots.saturating_sub(above))
                        .min(model_count.saturating_sub(active_model_idx + 1));
                    let extra_above = sibling_slots
                        .saturating_sub(above + below)
                        .min(active_model_idx.saturating_sub(above));
                    above += extra_above;
                    (active_model_idx - above, active_model_idx + 1 + below)
                };

                let mut body_lines: Vec<Line<'_>> = Vec::new();
                for (m_idx, model_id) in wizard
                    .pending_models
                    .iter()
                    .enumerate()
                    .take(end_idx)
                    .skip(start_idx)
                {
                    let is_model_active = m_idx == active_model_idx;
                    let escaped_id = display_single_line(model_id);
                    let default_tag = if m_idx == 0 { " (default)" } else { "" };
                    let draft = wizard.model_limit_drafts.get(model_id);
                    let max_val = draft.map_or("", |d| d.max_output_tokens.as_str());
                    let ctx_val = draft.map_or("", |d| d.context_window.as_str());
                    let efforts = draft.map_or([true; 5], |d| d.efforts);
                    let default_effort = draft.and_then(|d| d.default_reasoning_effort.as_deref());

                    if !is_model_active && model_count >= 2 {
                        let max_summary = if max_val.is_empty() { "unset" } else { max_val };
                        let ctx_summary = if ctx_val.is_empty() { "unset" } else { ctx_val };
                        let think_summary = draft.map_or_else(
                            || "all".to_owned(),
                            crate::app::provider::ModelLimitsDraft::summary_efforts,
                        );
                        let def_suffix = default_effort
                            .map(|d| format!(" · def {d}"))
                            .unwrap_or_default();
                        body_lines.push(Line::from(truncate_spans_display_width(
                            vec![
                                Span::styled(
                                    format!("  ▸ {escaped_id}{default_tag}"),
                                    Style::default().fg(theme.muted),
                                ),
                                Span::styled(
                                    format!(
                                        " · max {max_summary} · ctx {ctx_summary} · think {think_summary}{def_suffix}"
                                    ),
                                    Style::default().fg(theme.muted),
                                ),
                            ],
                            max_item_width,
                            theme,
                        )));
                        continue;
                    }

                    if active_card_lines > 1 {
                        body_lines.push(Line::from(truncate_spans_display_width(
                            vec![Span::styled(
                                format!("❯ {escaped_id}{default_tag}"),
                                Style::default()
                                    .fg(theme.accent)
                                    .add_modifier(Modifier::BOLD),
                            )],
                            max_item_width,
                            theme,
                        )));
                    }

                    let render_limit_line =
                        |label: &str, val: &str, focused: bool| -> Line<'static> {
                            let prefix = if compact { "  " } else { "│ " };
                            let label_style = if focused {
                                Style::default()
                                    .fg(theme.accent)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                Style::default().fg(theme.muted)
                            };
                            let mut spans = vec![
                                Span::styled(prefix.to_owned(), Style::default().fg(theme.accent)),
                                Span::styled(format!("{label}: "), label_style),
                            ];
                            if focused {
                                spans.push(Span::raw(format!("{val}▏")));
                            } else if val.is_empty() {
                                spans.push(Span::styled(
                                    "(unset)".to_owned(),
                                    Style::default().fg(theme.muted),
                                ));
                            } else {
                                spans.push(Span::raw(val.to_owned()));
                            }
                            Line::from(truncate_spans_display_width(spans, max_item_width, theme))
                        };

                    let max_label = if compact {
                        if is_anthropic {
                            "Max out (req)"
                        } else {
                            "Max out"
                        }
                    } else if is_anthropic {
                        "Max output tokens (required)"
                    } else {
                        "Max output tokens (optional)"
                    };
                    let ctx_label = if compact {
                        "Context"
                    } else {
                        "Context window (optional)"
                    };

                    if active_card_lines == 5 {
                        body_lines.push(render_limit_line(max_label, max_val, active_slot == 0));
                        body_lines.push(render_limit_line(ctx_label, ctx_val, active_slot == 1));
                        body_lines.push(render_effort_chips_line(
                            efforts,
                            effort_cursor,
                            active_slot == 2,
                            max_item_width,
                            theme,
                        ));
                        body_lines.push(render_default_effort_line(
                            default_effort,
                            active_slot == 3,
                            max_item_width,
                            compact,
                            theme,
                        ));
                    } else {
                        match active_slot {
                            0 => body_lines.push(render_limit_line(max_label, max_val, true)),
                            1 => body_lines.push(render_limit_line(ctx_label, ctx_val, true)),
                            2 => body_lines.push(render_effort_chips_line(
                                efforts,
                                effort_cursor,
                                true,
                                max_item_width,
                                theme,
                            )),
                            _ => body_lines.push(render_default_effort_line(
                                default_effort,
                                true,
                                max_item_width,
                                compact,
                                theme,
                            )),
                        }
                    }
                }
                frame.render_widget(Paragraph::new(body_lines), body_area);
            }

            if let Some((msg, color)) = status_message {
                frame.render_widget(
                    Paragraph::new(display_single_line(msg))
                        .wrap(Wrap { trim: false })
                        .style(Style::default().fg(color)),
                    rows[2],
                );
            }

            let hint = if wizard.saving {
                "Saving configuration and 0600 credentials..."
            } else if active_slot_is_effort(wizard) {
                if compact {
                    "Space/1-5/←→ toggle · a/n all/none · Ctrl-A sync · Enter save"
                } else {
                    "Space/1-5/←→ toggle · a all · n none · Ctrl-A sync all · Enter save · Esc back"
                }
            } else if active_slot_is_default_effort(wizard) {
                if compact {
                    "←→/Space cycle · d auto · Ctrl-A sync · Enter save"
                } else {
                    "←→/Space cycle default · d auto · PgUp/PgDn model · Ctrl-A sync all · Enter save · Esc back"
                }
            } else if compact {
                "Tab/↑↓ field · PgUp/Dn model · Ctrl-A sync · Enter save · Esc"
            } else {
                "Tab/↑↓ field · PgUp/PgDn model · Ctrl-A sync all · Enter/Ctrl-S save · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint)
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.muted)),
                rows[3],
            );
        }
        ProviderWizardStep::ConfiguredProviders
        | ProviderWizardStep::SelectPreset
        | ProviderWizardStep::Configure => {}
    }
}
