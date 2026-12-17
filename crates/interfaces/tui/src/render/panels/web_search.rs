use super::render_panel_header;
use crate::app::{
    App, SessionSearchSetting, WebSearchCredentialMode, WebSearchField, WebSearchPanelState,
    WebSearchStep, has_custom_backend_configured, has_official_deepseek_profile,
    provider::CredentialStoreCache,
};
use crate::text::display_single_line;
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use tars_kernel::definition::{
    CredentialRef, DEEPSEEK_SEARCH_API_ENDPOINT, is_deepseek_official_endpoint,
};

pub(super) fn web_search_panel(
    frame: &mut Frame<'_>,
    app: &App,
    state: &WebSearchPanelState,
    area: Rect,
    theme: &Theme,
) {
    let compact = area.width < 52 || area.height < 14;
    match state.step {
        WebSearchStep::Overview => render_overview(frame, app, state, area, theme, compact),
        WebSearchStep::SelectBackend => {
            render_select_backend(frame, app, state, area, theme, compact);
        }
        WebSearchStep::Configure => render_configure(frame, app, state, area, theme, compact),
    }
}

fn render_overview(
    frame: &mut Frame<'_>,
    app: &App,
    state: &WebSearchPanelState,
    area: Rect,
    theme: &Theme,
    compact: bool,
) {
    let error_rows = if state.error.is_empty() { 0u16 } else { 1u16 };
    let status_rows = if area.height < 10 { 0u16 } else { 1u16 };
    let top_gap = if area.height >= 16 && status_rows > 0 {
        1u16
    } else {
        0u16
    };
    let row_height = if compact { 1u16 } else { 2u16 };
    let section_gap = if area.height >= 16 {
        2u16
    } else if area.height >= 12 {
        1u16
    } else {
        0u16
    };
    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(status_rows),
        Constraint::Length(top_gap),
        Constraint::Length(row_height),
        Constraint::Length(section_gap),
        Constraint::Length(row_height),
        Constraint::Min(error_rows),
        Constraint::Length(1),
    ])
    .split(area);

    render_panel_header(
        frame,
        Line::styled(
            "Web search",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        rows[0],
        theme,
    );

    if status_rows > 0 {
        let active_summary = app
            .entries
            .get(app.selected)
            .map(|entry| app.web_search_status_for_entry(entry))
            .unwrap_or_else(|| app.describe_client_search_backend(None));
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("Effective: {active_summary}"),
                Style::default().fg(theme.muted),
            )),
            rows[1],
        );
    }

    let amber_style = Style::default()
        .fg(theme.amber)
        .add_modifier(Modifier::BOLD);
    let label_style = |selected: bool| {
        if selected {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        }
    };
    let status_selected = state.overview_cursor == 0;
    let status_desc = match state.session_setting {
        SessionSearchSetting::On => {
            "Enable native server search or client web_search for this conversation"
        }
        SessionSearchSetting::Off => {
            "Disable both native and client web search for this conversation"
        }
        SessionSearchSetting::Default => "Follow active profile / preset defaults",
    };
    let status_title = Line::from(vec![
        Span::styled(
            if status_selected { "❯ " } else { "  " },
            label_style(status_selected),
        ),
        Span::styled("Status: ", label_style(status_selected)),
        Span::styled(state.session_setting.short_label(), amber_style),
    ]);
    render_selectable_row(
        frame,
        rows[3],
        status_title,
        (!compact).then(|| format!("    ←/→ change (on · off · auto) · {status_desc}")),
        status_selected,
        theme,
    );

    let backend_selected = state.overview_cursor == 1;
    let backend_disabled = app
        .options
        .config
        .web_search()
        .is_some_and(|cfg| cfg.enabled == Some(false));
    let backend_name = app.current_backend_display_name();
    let backend_detail = app.describe_client_search_backend(None);
    let backend_value_style = if backend_disabled {
        Style::default().fg(theme.muted)
    } else {
        amber_style
    };
    let mut backend_spans = vec![
        Span::styled(
            if backend_selected { "❯ " } else { "  " },
            label_style(backend_selected),
        ),
        Span::styled(
            "Current web search backend: ",
            label_style(backend_selected),
        ),
        Span::styled(backend_name, backend_value_style),
    ];
    if backend_disabled {
        backend_spans.push(Span::styled(
            "  [disabled]",
            Style::default().fg(theme.muted),
        ));
    }
    render_selectable_row(
        frame,
        rows[5],
        Line::from(backend_spans),
        (!compact).then(|| format!("    {backend_detail}")),
        backend_selected,
        theme,
    );

    if error_rows > 0 {
        frame.render_widget(
            Paragraph::new(state.error.as_str()).style(Style::default().fg(theme.warn)),
            rows[6],
        );
    }

    let hint = if compact {
        "↑↓ · ←→ · Enter · Esc"
    } else if state.overview_cursor == 0 {
        "←/→ switch status · Enter apply · ↑↓ move · Esc close"
    } else {
        "Enter select / configure backend · ↑↓ move · Esc close"
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(theme.muted)),
        rows[7],
    );
}

fn render_selectable_row(
    frame: &mut Frame<'_>,
    area: Rect,
    title: Line<'static>,
    subtitle: Option<String>,
    selected: bool,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    if selected {
        frame
            .buffer_mut()
            .set_style(area, Style::default().bg(theme.surface));
    }
    let mut lines = vec![title];
    if let Some(detail) = subtitle
        && area.height >= 2
    {
        lines.push(Line::styled(detail, Style::default().fg(theme.muted)));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_select_backend(
    frame: &mut Frame<'_>,
    app: &App,
    state: &WebSearchPanelState,
    area: Rect,
    theme: &Theme,
    compact: bool,
) {
    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);
    render_panel_header(
        frame,
        Line::styled(
            "Web search backend  (select provider or add custom)",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        rows[0],
        theme,
    );

    let ws = app.options.config.web_search();
    let backend_disabled = ws.is_some_and(|cfg| cfg.enabled == Some(false));
    let custom_active = has_custom_backend_configured(&app.options.config);
    let deepseek_selected = !custom_active;
    let deepseek_cred = match ws.and_then(|c| c.credential.as_ref()) {
        Some(CredentialRef::Store(name)) if !custom_active => {
            let stored = match &app.credential_store_cache {
                CredentialStoreCache::Loaded(_) if !app.credential_store_cache.contains(name) => {
                    "missing key"
                }
                _ => "stored",
            };
            format!("cred:{} ({stored})", display_single_line(name))
        }
        Some(CredentialRef::Environment(var)) if !custom_active => {
            format!("env:{}", display_single_line(var))
        }
        _ if has_official_deepseek_profile(&app.options.config) => {
            "auto (reuses DeepSeek profile key)".to_owned()
        }
        _ => "API key not set — Enter to configure".to_owned(),
    };
    let amber_style = Style::default()
        .fg(theme.amber)
        .add_modifier(Modifier::BOLD);
    let label_style = |selected: bool| {
        if selected {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        }
    };

    let mut entries: Vec<(Vec<Span<'static>>, String)> = vec![(
        if deepseek_selected && !backend_disabled {
            vec![Span::styled("DeepSeek Search  [enabled]", amber_style)]
        } else if deepseek_selected {
            vec![
                Span::raw("DeepSeek Search"),
                Span::styled("  [disabled]", Style::default().fg(theme.muted)),
            ]
        } else {
            vec![Span::raw("DeepSeek Search")]
        },
        format!("{DEEPSEEK_SEARCH_API_ENDPOINT} · {deepseek_cred}"),
    )];

    if custom_active
        && let Some(cfg) = ws
        && let Some(ep) = &cfg.endpoint
        && !is_deepseek_official_endpoint(Some(ep))
    {
        let cred = match &cfg.credential {
            Some(CredentialRef::Store(name)) => format!("cred:{}", display_single_line(name)),
            Some(CredentialRef::Environment(var)) => format!("env:{}", display_single_line(var)),
            None => "no credential".to_owned(),
        };
        let label = format!("Custom: {}", display_single_line(ep));
        let title_spans = if backend_disabled {
            vec![
                Span::raw(label),
                Span::styled("  [disabled]", Style::default().fg(theme.muted)),
            ]
        } else {
            vec![Span::styled(format!("{label}  [enabled]"), amber_style)]
        };
        entries.push((title_spans, format!("{} · {cred}", display_single_line(ep))));
    }

    entries.push((
        vec![Span::raw("+ Add custom search provider")],
        "Configure custom endpoint URL, credential entry or env var, and API key".to_owned(),
    ));

    let active_idx = state.selected_preset.min(entries.len() - 1);
    let row_height = if compact { 1u16 } else { 2u16 };
    let mut constraints = Vec::with_capacity(entries.len() + 1);
    constraints.extend(std::iter::repeat_n(
        Constraint::Length(row_height),
        entries.len(),
    ));
    constraints.push(Constraint::Min(0));
    let item_rects = Layout::vertical(constraints).split(rows[1]);
    for (idx, (mut title_spans, detail)) in entries.into_iter().enumerate() {
        let selected = idx == active_idx;
        for span in &mut title_spans {
            if span.style.fg.is_none() {
                span.style = label_style(selected);
            }
        }
        let mut line_spans = Vec::with_capacity(title_spans.len() + 1);
        line_spans.push(Span::styled(
            if selected { "❯ " } else { "  " },
            label_style(selected),
        ));
        line_spans.extend(title_spans);
        render_selectable_row(
            frame,
            item_rects[idx],
            Line::from(line_spans),
            (!compact).then(|| format!("    {detail}")),
            selected,
            theme,
        );
    }

    let hint = if compact {
        "↑↓/jk · Enter set API key · Esc back"
    } else {
        "↑↓ / j k select provider · Enter configure & set API key · Esc back"
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(theme.muted)),
        rows[2],
    );
}

fn render_configure(
    frame: &mut Frame<'_>,
    app: &App,
    state: &WebSearchPanelState,
    area: Rect,
    theme: &Theme,
    compact: bool,
) {
    let fields = state.fields();
    let active_idx = state.active_field.min(fields.len().saturating_sub(1));
    let ultra_compact = area.height < 12;
    let info_rows = if ultra_compact || compact { 0u16 } else { 1u16 };
    let title_rows = if ultra_compact { 1u16 } else { 2u16 };
    let field_height = if ultra_compact { 2u16 } else { 3u16 };
    let hint_rows = if compact || ultra_compact { 1u16 } else { 2u16 };
    let error_reserve = if ultra_compact { 0u16 } else { 1u16 };

    let avail = area
        .height
        .saturating_sub(title_rows + info_rows + error_reserve + hint_rows);
    let max_visible = usize::from(avail / field_height).max(1);
    let shown: Vec<usize> = if fields.len() <= max_visible {
        (0..fields.len()).collect()
    } else {
        let half = max_visible / 2;
        let start = active_idx
            .saturating_sub(half)
            .min(fields.len() - max_visible);
        (start..start + max_visible).collect()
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

    let title = if state.is_custom && state.editing_existing {
        "Configure custom search provider"
    } else if state.is_custom {
        "Add custom search provider"
    } else {
        "Configure DeepSeek Search"
    };
    render_panel_header(
        frame,
        Line::styled(
            title,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        rows[0],
        theme,
    );

    let mut row_cursor = 1;
    if info_rows > 0 {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "API keys save to 0600 credentials.toml; config.toml stores provider & reference only",
                Style::default().fg(theme.muted),
            )),
            rows[row_cursor],
        );
        row_cursor += 1;
    }

    for &idx in &shown {
        let field = fields[idx];
        let active = idx == active_idx;
        let is_cycle = matches!(
            field,
            WebSearchField::BackendEnabled | WebSearchField::CredentialMode
        );
        let (label, value_display) = match field {
            WebSearchField::BackendEnabled => (
                "Backend enabled (←/→/Space)".to_owned(),
                format!("◀ {} ▶", state.backend_enabled.label()),
            ),
            WebSearchField::Endpoint => (
                if state.is_custom {
                    "Endpoint URL (required http:// or https://)".to_owned()
                } else {
                    "Endpoint URL (blank = https://api.deepseek.com/v1/tools/search)".to_owned()
                },
                state.endpoint.clone(),
            ),
            WebSearchField::CredentialMode => (
                if state.is_custom {
                    "Credential source (←/→/Space)".to_owned()
                } else {
                    "Credential source (←/→/Space · auto reuses DeepSeek profile)".to_owned()
                },
                format!("◀ {} ▶", state.cred_mode.label()),
            ),
            WebSearchField::CredentialTarget => match state.cred_mode {
                WebSearchCredentialMode::Store => (
                    "Credential entry name (credentials.toml)".to_owned(),
                    state.credential_name.clone(),
                ),
                WebSearchCredentialMode::Environment => (
                    "Environment variable name (api_key_env)".to_owned(),
                    state.env_var.clone(),
                ),
                WebSearchCredentialMode::Auto => (String::new(), String::new()),
            },
            WebSearchField::ApiKey => {
                let cred_name = state.credential_name.trim();
                let suffix = if state.api_key.is_empty() {
                    match &app.credential_store_cache {
                        CredentialStoreCache::Loaded(_)
                            if app.credential_store_cache.contains(cred_name) =>
                        {
                            " [stored · leave blank to keep]".to_owned()
                        }
                        CredentialStoreCache::Loaded(_) if !cred_name.is_empty() => format!(
                            " [enter key to save to '{}']",
                            display_single_line(cred_name)
                        ),
                        CredentialStoreCache::Unknown if !cred_name.is_empty() => {
                            " [enter key or leave blank to keep]".to_owned()
                        }
                        _ => String::new(),
                    }
                } else {
                    String::new()
                };
                (format!("API Key{suffix}"), state.masked_api_key())
            }
            WebSearchField::MaxResults => (
                "Max results per query (1..=50, blank = 10)".to_owned(),
                state.max_results.clone(),
            ),
            WebSearchField::TimeoutSecs => (
                "HTTP timeout seconds (1..=120, blank = 30)".to_owned(),
                state.timeout_secs.clone(),
            ),
        };

        let block = Block::default()
            .borders(Borders::BOTTOM)
            .title(label)
            .border_style(Style::default().fg(if active { theme.accent } else { theme.muted }));
        let inner = block.inner(rows[row_cursor]);
        frame.render_widget(block, rows[row_cursor]);
        let display = if active && !is_cycle {
            format!("{value_display}▏")
        } else {
            value_display
        };
        let style = if active && is_cycle {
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
        Paragraph::new(state.error.as_str())
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(theme.warn)),
        rows[row_cursor],
    );

    let hint = if state.saving {
        "Saving [web_search] configuration and 0600 credentials..."
    } else if compact {
        "Tab field · ←→/Space · Enter/Ctrl-S save · Esc back"
    } else {
        "Tab / ↑↓ field · ←/→/Space cycle · Enter / Ctrl-S save · Esc back"
    };
    frame.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(theme.muted)),
        rows[row_cursor + 1],
    );
}
