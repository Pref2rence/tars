use crate::app::layout::truncate_spans_display_width;
use crate::app::{
    App,
    provider::{ProviderFieldKind, ProviderWizardState, ProviderWizardStep},
};
use crate::text::display_single_line;
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};

use super::list_highlight_style;
use super::provider_wizard_steps::render_model_steps;

pub(super) fn provider_wizard(
    frame: &mut Frame<'_>,
    app: &App,
    wizard: &ProviderWizardState,
    drawer: &mut super::Drawer,
    theme: &Theme,
) {
    let compact = drawer.available().height < 16 || drawer.available().width < 46;
    let size = match wizard.step {
        ProviderWizardStep::ConfiguredProviders => {
            let count = app.options.config.model_profiles().len();
            super::Size::List(usize::from(count == 0) + (count + 1) * if compact { 1 } else { 2 })
        }
        ProviderWizardStep::SelectPreset => {
            super::Size::List(tars_config::PROVIDER_PRESETS.len() + if compact { 1 } else { 2 })
        }
        _ => super::Size::Form,
    };
    let form = matches!(size, super::Size::Form);
    let area = drawer.place(frame, size);
    let compact = compact || (form && area.height < 16);
    match wizard.step {
        ProviderWizardStep::ConfiguredProviders => {
            let profiles = app.options.config.model_profiles();
            let active_profile = app
                .entries
                .get(app.selected)
                .and_then(|e| {
                    e.session
                        .as_ref()
                        .and_then(|s| s.active_profile())
                        .or_else(|| e.profile().map(str::to_owned))
                })
                .or_else(|| app.options.profile.clone())
                .or_else(|| app.options.config.default_profile().map(str::to_owned));
            let default_profile = app.options.config.default_profile();
            let intro_rows = if profiles.is_empty() { 1u16 } else { 0u16 };
            let rows = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(intro_rows),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            super::render_panel_header(
                frame,
                Line::styled(
                    "Model providers",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                rows[0],
                theme,
            );
            if intro_rows > 0 {
                frame.render_widget(
                    Paragraph::new("No model providers configured yet.")
                        .style(Style::default().fg(theme.muted)),
                    rows[1],
                );
            }
            let mut items: Vec<ListItem<'_>> = profiles
                .iter()
                .map(|(name, profile)| {
                    let escaped_name = display_single_line(name);
                    let mut badges = String::new();
                    if active_profile.as_deref() == Some(name.as_str()) {
                        badges.push_str("  [active]");
                    }
                    if default_profile == Some(name.as_str()) {
                        badges.push_str("  [default]");
                    }
                    let title = format!("{escaped_name}  ({}){badges}", profile.provider.as_str());
                    if compact {
                        ListItem::new(Line::from(title))
                    } else {
                        let avail = profile.available_models();
                        let primary = avail.first().map_or_else(
                            || display_single_line(&profile.model),
                            |m| display_single_line(m),
                        );
                        let models_label = if avail.len() > 1 {
                            format!("{primary} (+{})", avail.len() - 1)
                        } else {
                            primary
                        };
                        let cred_label = match &profile.credential {
                            tars_kernel::definition::CredentialRef::Store(cred_name) => {
                                match &app.credential_store_cache {
                                    crate::app::provider::CredentialStoreCache::Unknown => {
                                        "stored".to_owned()
                                    }
                                    crate::app::provider::CredentialStoreCache::Loaded(_)
                                        if app.credential_store_cache.contains(cred_name) =>
                                    {
                                        "stored".to_owned()
                                    }
                                    _ => {
                                        format!("missing cred '{}'", display_single_line(cred_name))
                                    }
                                }
                            }
                            tars_kernel::definition::CredentialRef::Environment(var) => {
                                format!("env:{}", display_single_line(var))
                            }
                        };
                        let mut detail = format!("  {models_label} · {cred_label}");
                        if let Some(tokens) = profile.effective_max_output_tokens(&profile.model) {
                            detail.push_str(&format!(" · max_output_tokens {tokens}"));
                        }
                        if let Some(window) = profile.effective_context_window(&profile.model) {
                            detail.push_str(&format!(" · context_window {window}"));
                        }
                        if profile.endpoint.is_some() {
                            detail.push_str(" · custom endpoint");
                        }
                        ListItem::new(vec![
                            Line::from(title),
                            Line::styled(detail, Style::default().fg(theme.muted)),
                        ])
                    }
                })
                .collect();
            items.push(if compact {
                ListItem::new(Line::from("+ Add model provider"))
            } else {
                ListItem::new(vec![
                    Line::from("+ Add model provider"),
                    Line::styled(
                        "  Choose a built-in preset or configure a custom provider",
                        Style::default().fg(theme.muted),
                    ),
                ])
            });
            let mut state = ListState::default()
                .with_selected(Some(wizard.configured_cursor.min(items.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                rows[2],
                &mut state,
            );
            let hint = if compact {
                "↑↓/jk · Enter · Esc"
            } else {
                "↑↓ / j k select · Enter edit / add · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                rows[3],
            );
        }
        ProviderWizardStep::SelectPreset => {
            let rows = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            super::render_panel_header(
                frame,
                Line::styled(
                    "Add model provider (1/4 · select preset)",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                rows[0],
                theme,
            );
            let profiles = app.options.config.model_profiles();
            let mut items: Vec<ListItem<'_>> = tars_config::PROVIDER_PRESETS
                .iter()
                .map(|preset| {
                    let configured = profiles.contains_key(preset.id)
                        || app.credential_store_cache.contains(preset.id);
                    let badge = if configured { "  [configured]" } else { "" };
                    ListItem::new(Line::from(format!(
                        "{}  ({}){badge}",
                        preset.label,
                        preset.provider.as_str()
                    )))
                })
                .collect();
            items.push(if compact {
                ListItem::new(Line::from("Custom provider"))
            } else {
                ListItem::new(vec![
                    Line::from("Custom provider"),
                    Line::styled(
                        "  Configure protocol, endpoint URL, API key, and models",
                        Style::default().fg(theme.muted),
                    ),
                ])
            });
            let mut state = ListState::default()
                .with_selected(Some(wizard.selected_preset.min(items.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                rows[1],
                &mut state,
            );
            let hint = if compact {
                "↑↓/jk · Enter · Esc"
            } else {
                "↑↓ / j k select · Enter next · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                rows[2],
            );
        }
        ProviderWizardStep::Configure => {
            let fields = wizard.fields();
            let active_idx = wizard.active_field.min(fields.len().saturating_sub(1));
            let ultra_compact = area.height < 10;
            let info_rows = if wizard.is_custom || compact || ultra_compact {
                0u16
            } else {
                1u16
            };
            let title_rows = if ultra_compact { 1u16 } else { 2u16 };
            let field_height = if ultra_compact { 2u16 } else { 3u16 };
            let hint_rows = if compact || ultra_compact { 1u16 } else { 2u16 };
            let error_reserve = if ultra_compact { 0u16 } else { 1u16 };
            let field_slots_avail = area
                .height
                .saturating_sub(title_rows + info_rows + error_reserve + hint_rows);
            let shown: Vec<usize> =
                if usize::from(field_slots_avail) < fields.len() * usize::from(field_height) {
                    vec![active_idx]
                } else {
                    (0..fields.len()).collect()
                };
            let mut sizes = vec![Constraint::Length(title_rows)];
            if info_rows > 0 {
                sizes.push(Constraint::Length(info_rows));
            }
            sizes.extend(std::iter::repeat_n(
                Constraint::Length(field_height),
                shown.len(),
            ));
            sizes.push(Constraint::Min(error_reserve));
            sizes.push(Constraint::Length(hint_rows));
            let rows = Layout::vertical(sizes).split(area);

            let title = if wizard.editing_existing {
                format!(
                    "Edit provider: {} (2/4)",
                    display_single_line(&wizard.profile_name)
                )
            } else if wizard.is_custom {
                "Configure custom provider (2/4)".to_owned()
            } else {
                format!("Configure {} (2/4)", wizard.preset_label)
            };
            frame.render_widget(
                Paragraph::new(title).style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                rows[0],
            );

            let mut row_cursor = 1;
            if info_rows > 0 {
                let info_line = if wizard.editing_existing {
                    format!(
                        "Profile: {}  (leave API key blank to keep stored credential)",
                        display_single_line(&wizard.profile_name)
                    )
                } else {
                    format!(
                        "Provider: {} ({})",
                        wizard.preset_label,
                        wizard.provider.as_str()
                    )
                };
                frame.render_widget(
                    Paragraph::new(Line::styled(info_line, Style::default().fg(theme.muted))),
                    rows[row_cursor],
                );
                row_cursor += 1;
            }

            let existing_cred = wizard.effective_existing_credential(&app.options.config);
            for &idx in &shown {
                let kind = fields[idx];
                let active = idx == active_idx;
                let (label, value_display) = match kind {
                    ProviderFieldKind::Protocol => (
                        "Protocol (←/→/Space)".to_owned(),
                        format!("◀ {} ▶", wizard.provider.as_str()),
                    ),
                    ProviderFieldKind::Endpoint => (
                        "Endpoint (full HTTP/HTTPS URL)".to_owned(),
                        wizard.endpoint.clone(),
                    ),
                    ProviderFieldKind::ProfileName => (
                        "Profile / credential name".to_owned(),
                        wizard.profile_name.clone(),
                    ),
                    ProviderFieldKind::ApiKey => {
                        let suffix = if wizard.ollama_default_hint {
                            " [local default · replace if your server requires auth]".to_owned()
                        } else if wizard.api_key.is_empty() {
                            match &existing_cred {
                                Some(tars_kernel::definition::CredentialRef::Store(name))
                                    if matches!(
                                        app.credential_store_cache,
                                        crate::app::provider::CredentialStoreCache::Unknown
                                    ) || app.credential_store_cache.contains(name) =>
                                {
                                    " [stored · leave blank to keep]".to_owned()
                                }
                                Some(tars_kernel::definition::CredentialRef::Store(name)) => {
                                    format!(
                                        " [missing stored credential '{}']",
                                        display_single_line(name)
                                    )
                                }
                                Some(tars_kernel::definition::CredentialRef::Environment(var)) => {
                                    format!(
                                        " [env:{} · enter key to migrate]",
                                        display_single_line(var)
                                    )
                                }
                                None if app
                                    .credential_store_cache
                                    .contains(wizard.profile_name.trim()) =>
                                {
                                    " [stored · leave blank to keep]".to_owned()
                                }
                                None => String::new(),
                            }
                        } else {
                            String::new()
                        };
                        (format!("API Key{suffix}"), wizard.masked_api_key())
                    }
                };
                let block = Block::default()
                    .borders(Borders::BOTTOM)
                    .title(label)
                    .border_style(Style::default().fg(if active {
                        theme.accent
                    } else {
                        theme.muted
                    }));
                let inner = block.inner(rows[row_cursor]);
                frame.render_widget(block, rows[row_cursor]);
                let display = if active && kind != ProviderFieldKind::Protocol {
                    format!("{value_display}▏")
                } else {
                    value_display
                };
                let style = if active && kind == ProviderFieldKind::Protocol {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                frame.render_widget(Paragraph::new(display).style(style), inner);
                row_cursor += 1;
            }

            frame.render_widget(
                Paragraph::new(wizard.error.as_str())
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.warn)),
                rows[row_cursor],
            );
            let hint = if wizard.saving {
                "Saving configuration and 0600 credentials..."
            } else if compact {
                "Tab field · Enter next · Ctrl-S save · Esc back"
            } else if wizard.is_custom || wizard.editing_existing {
                "Tab / ↑↓ field · ←/→/Space protocol · Enter next · Ctrl-S save · Esc back"
            } else {
                "Tab / ↑↓ field · Enter next · Ctrl-S save · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint)
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.muted)),
                rows[row_cursor + 1],
            );
        }
        ProviderWizardStep::SelectModels | ProviderWizardStep::ConfigureModels => {
            render_model_steps(frame, app, wizard, area, compact, theme);
        }
    }
}
pub(super) fn active_slot_is_effort(wizard: &ProviderWizardState) -> bool {
    !wizard.pending_models.is_empty()
        && wizard.model_config_cursor % crate::app::provider::MODEL_CONFIG_SLOT_COUNT == 2
}

pub(super) fn active_slot_is_default_effort(wizard: &ProviderWizardState) -> bool {
    !wizard.pending_models.is_empty()
        && wizard.model_config_cursor % crate::app::provider::MODEL_CONFIG_SLOT_COUNT == 3
}

pub(super) fn render_default_effort_line(
    default_effort: Option<&str>,
    focused: bool,
    max_width: usize,
    compact: bool,
    theme: &Theme,
) -> Line<'static> {
    let prefix = if compact { "  " } else { "│ " };
    let label = if compact {
        "Default: "
    } else {
        "Default effort: "
    };
    let label_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };
    let val_text = default_effort.unwrap_or("auto");
    let val_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else if default_effort.is_some() {
        Style::default().fg(theme.primary)
    } else {
        Style::default().fg(theme.muted)
    };
    let mut spans = vec![
        Span::styled(prefix.to_owned(), Style::default().fg(theme.accent)),
        Span::styled(label.to_owned(), label_style),
        Span::styled(format!("< {val_text} >"), val_style),
    ];
    if !compact && default_effort.is_none() {
        spans.push(Span::styled(
            " (profile or last used)".to_owned(),
            Style::default().fg(theme.muted),
        ));
    }
    Line::from(truncate_spans_display_width(spans, max_width, theme))
}

pub(super) fn render_effort_chips_line(
    efforts: [bool; 5],
    effort_cursor: usize,
    focused: bool,
    max_width: usize,
    theme: &Theme,
) -> Line<'static> {
    const FULL_LABELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    const COMPACT_LABELS: [&str; 5] = ["L", "M", "H", "XH", "Max"];

    let full_chips: Vec<String> = (0..5)
        .map(|i| {
            let mark = if efforts[i] { '✓' } else { ' ' };
            format!("[{mark}] {}", FULL_LABELS[i])
        })
        .collect();
    let full_prefix = "│ Thinking: ";
    let full_chips_width: usize = full_chips.iter().map(|s| s.chars().count()).sum::<usize>() + 4;
    let use_full = full_prefix.chars().count() + full_chips_width <= max_width;

    let (prefix_str, chips): (&str, Vec<String>) = if use_full {
        (full_prefix, full_chips)
    } else {
        let compact_prefix = if max_width < 40 {
            "Think: "
        } else {
            "│ Think: "
        };
        let compact_chips = (0..5)
            .map(|i| {
                let mark = if efforts[i] { '✓' } else { ' ' };
                format!("[{mark}]{}", COMPACT_LABELS[i])
            })
            .collect();
        (compact_prefix, compact_chips)
    };

    let prefix_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };

    let prefix_width = prefix_str.chars().count();
    let available = max_width.saturating_sub(prefix_width);
    let mut start = 0usize;
    let mut end = 4usize;

    let total_all: usize = chips.iter().map(|s| s.chars().count()).sum::<usize>() + 4;
    if total_all > available {
        let cursor = effort_cursor.min(4);
        start = cursor;
        end = cursor;
        let mut used = chips[cursor].chars().count();
        loop {
            let mut grew = false;
            if end < 4 {
                let add = 1 + chips[end + 1].chars().count();
                let left_arrow = if start > 0 { 2 } else { 0 };
                let right_arrow = if end + 1 < 4 { 2 } else { 0 };
                if used + add + left_arrow + right_arrow <= available {
                    end += 1;
                    used += add;
                    grew = true;
                }
            }
            if start > 0 {
                let add = 1 + chips[start - 1].chars().count();
                let left_arrow = if start - 1 > 0 { 2 } else { 0 };
                let right_arrow = if end < 4 { 2 } else { 0 };
                if used + add + left_arrow + right_arrow <= available {
                    start -= 1;
                    used += add;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
    }

    let mut spans = Vec::new();
    if use_full || max_width >= 40 {
        let body_label = prefix_str.strip_prefix("│ ").unwrap_or(prefix_str);
        spans.push(Span::styled(
            "│ ".to_owned(),
            Style::default().fg(theme.accent),
        ));
        spans.push(Span::styled(body_label.to_owned(), prefix_style));
    } else {
        spans.push(Span::styled(prefix_str.to_owned(), prefix_style));
    }

    if start > 0 {
        spans.push(Span::styled(
            "‹ ".to_owned(),
            Style::default().fg(theme.muted),
        ));
    }
    for (pos, idx) in (start..=end).enumerate() {
        if pos > 0 {
            spans.push(Span::raw(" ".to_owned()));
        }
        let is_cur = focused && idx == effort_cursor.min(4);
        let style = if is_cur {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else if efforts[idx] {
            Style::default().fg(theme.primary)
        } else {
            Style::default().fg(theme.muted)
        };
        spans.push(Span::styled(chips[idx].clone(), style));
    }
    if end < 4 {
        spans.push(Span::styled(
            " ›".to_owned(),
            Style::default().fg(theme.muted),
        ));
    }

    Line::from(truncate_spans_display_width(spans, max_width, theme))
}
