use crate::app::layout::truncate_spans_display_width;
use crate::app::{App, RewindPanelState, RewindStep};
use crate::text::display_single_line;
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};

use super::{list_highlight_style, render_panel_header};

pub(super) fn repair_panel(
    frame: &mut Frame<'_>,
    app: &App,
    panel: &crate::app::repair::RepairPanel,
    area: Rect,
    theme: &Theme,
) {
    use crate::app::repair::RepairRiskTone;

    let regions = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .split(area);

    let header_title = if panel.pending_submit.is_some() {
        "Before sending your message · interrupted tool calls"
    } else {
        "Continue after interruption · material repair"
    };
    render_panel_header(
        frame,
        Line::styled(
            header_title,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        regions[0],
        theme,
    );

    if panel.show_details || panel.options.is_empty() {
        let lines: Vec<_> = crate::transcript::detail_rows(&panel.lines, regions[1].width)
            .skip(panel.scroll)
            .take(usize::from(regions[1].height))
            .map(|line| {
                Line::from(tars_app::permission::escape_untrusted_text(line).replace('\t', "    "))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), regions[1]);
    } else {
        let mut summary_lines: Vec<Line<'static>> = Vec::new();
        if !panel.summary_headline.is_empty() {
            summary_lines.push(Line::styled(
                tars_app::permission::escape_untrusted_text(&panel.summary_headline),
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if panel.workspace_auto_repair {
            summary_lines.push(Line::styled(
                "Workspace auto-repair: ON (press u to require confirmation again)",
                Style::default().fg(theme.accent),
            ));
        }
        if let Some(reason) = &panel.adoption_reason {
            summary_lines.push(Line::styled(
                tars_app::permission::escape_untrusted_text(reason),
                Style::default().fg(theme.warn),
            ));
        }
        if let Some(err) = &panel.save_error_note {
            summary_lines.push(Line::styled(
                tars_app::permission::escape_untrusted_text(err),
                Style::default().fg(theme.err),
            ));
        }

        const MAX_CALL_ROWS: usize = 6;
        for row in panel.call_rows.iter().take(MAX_CALL_ROWS) {
            let mut spans = vec![
                Span::styled("  • ", Style::default().fg(theme.muted)),
                Span::raw(tars_app::permission::escape_untrusted_text(&row.label)),
            ];
            if let Some((badge, tone)) = row.risk_badge {
                let badge_color = match tone {
                    RepairRiskTone::FileWrite | RepairRiskTone::Command => theme.warn,
                    RepairRiskTone::External => theme.err,
                };
                spans.push(Span::raw(" "));
                spans.push(Span::styled(badge, Style::default().fg(badge_color)));
            }
            summary_lines.push(Line::from(spans));
        }
        let omitted_calls = panel.total_unpaired.saturating_sub(MAX_CALL_ROWS);
        if omitted_calls > 0 {
            summary_lines.push(Line::styled(
                format!("  … +{omitted_calls} more interrupted call(s) (press d for details)"),
                Style::default().fg(theme.muted),
            ));
        }

        for note in panel.warning_notes.iter().take(4) {
            summary_lines.push(Line::styled(
                format!("  {}", tars_app::permission::escape_untrusted_text(note)),
                Style::default().fg(theme.warn),
            ));
        }
        if let Some(preview) = &panel.plan_summary_line {
            summary_lines.push(Line::styled(
                tars_app::permission::escape_untrusted_text(preview),
                Style::default().fg(theme.accent),
            ));
        }
        summary_lines.push(Line::default());

        let summary_height = (summary_lines.len() as u16).min(regions[1].height.saturating_sub(3));
        let body_regions =
            Layout::vertical([Constraint::Length(summary_height), Constraint::Min(1)])
                .split(regions[1]);
        frame.render_widget(
            Paragraph::new(summary_lines).wrap(Wrap { trim: false }),
            body_regions[0],
        );

        let max_item_width = usize::from(body_regions[1].width).saturating_sub(2);
        let items: Vec<ListItem<'_>> = panel
            .options
            .iter()
            .map(|opt| {
                let title = truncate_spans_display_width(
                    vec![Span::raw(tars_app::permission::escape_untrusted_text(
                        &opt.label,
                    ))],
                    max_item_width,
                    theme,
                );
                let detail = truncate_spans_display_width(
                    vec![Span::styled(
                        format!(
                            "  {}",
                            tars_app::permission::escape_untrusted_text(&opt.detail)
                        ),
                        Style::default().fg(theme.muted),
                    )],
                    max_item_width,
                    theme,
                );
                ListItem::new(vec![Line::from(title), Line::from(detail)])
            })
            .collect();
        let mut state = ListState::default().with_selected(Some(
            panel.selected_option.min(items.len().saturating_sub(1)),
        ));
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("❯ ")
                .highlight_style(list_highlight_style(theme)),
            body_regions[1],
            &mut state,
        );
    }

    let hint = if panel.busy {
        "Waiting for local work / saving…\nEsc closes this view; no work is resumed."
    } else if panel.show_details {
        if panel.plan.is_some() {
            "Enter apply this preview · d hide details · ↑↓ PgUp PgDn scroll\nF7 refresh · Ctrl-R retry save · Esc keep materials · F4 next session"
        } else {
            "d hide details · ↑↓ PgUp PgDn scroll · F7 refresh\nCtrl-R retry save · Esc keep materials · F4 next session"
        }
    } else if panel.plan.is_some() {
        if app.is_repair_guarded() {
            "Enter apply this preview (guard active — wait 0.5s) · ↑↓ select · d details\nEsc keep materials · F7 refresh · Ctrl-R retry save · F4 next session"
        } else {
            "Enter apply this preview · ↑↓ select · d details · F7 refresh\nEsc keep materials · Ctrl-R retry save · Ctrl-E export · F4 next session"
        }
    } else if panel.options.is_empty() {
        "Esc return to draft · F7 refresh · Ctrl-R retry save · Ctrl-E export"
    } else {
        "↑↓ select · Enter prepare · d details · F7 refresh\nEsc keep materials · Ctrl-R retry save · Ctrl-E export"
    };
    let hint_style = if app.is_repair_guarded() {
        Style::default().fg(theme.muted).add_modifier(Modifier::DIM)
    } else {
        Style::default()
            .fg(theme.muted)
            .remove_modifier(Modifier::DIM)
    };
    frame.render_widget(
        Paragraph::new(hint)
            .wrap(Wrap { trim: false })
            .style(hint_style),
        regions[2],
    );
}

pub(super) fn rewind_panel(
    frame: &mut Frame<'_>,
    panel: &RewindPanelState,
    area: Rect,
    theme: &Theme,
) {
    match &panel.step {
        RewindStep::SelectPoint => {
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!(
                    "Rewind to turn checkpoint · Page {}{}",
                    panel.page + 1,
                    if panel.more { " · more ↓" } else { "" }
                ))
                .style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                regions[0],
            );
            let max_item_width = usize::from(regions[1].width).saturating_sub(2);
            let items: Vec<ListItem<'_>> = panel
                .points
                .iter()
                .map(|point| {
                    let short_id = point.checkpoint_id.get(..8).unwrap_or(&point.checkpoint_id);
                    let prompt = display_single_line(&point.prompt_preview);
                    let mut line1_spans = vec![Span::raw(format!(
                        "turn #{} · {short_id} · {prompt}",
                        point.turn_seq
                    ))];
                    if !point.can_rewind_conversation {
                        let tag = if point
                            .conversation_block_reason
                            .as_deref()
                            .is_some_and(|r| r.contains("compaction"))
                        {
                            "  [files-only: crossed compaction]"
                        } else {
                            "  [files-only: conversation blocked]"
                        };
                        line1_spans.push(Span::styled(tag, Style::default().fg(theme.warn)));
                    }
                    line1_spans = truncate_spans_display_width(line1_spans, max_item_width, theme);
                    let files_detail = if point.files_changed.is_empty() {
                        "  no files modified in this turn".to_owned()
                    } else {
                        let preview_names: Vec<String> = point
                            .files_changed
                            .iter()
                            .take(4)
                            .map(|f| display_single_line(f))
                            .collect();
                        let extra = point.files_changed.len().saturating_sub(4);
                        if extra > 0 {
                            format!(
                                "  {} file(s): {}, +{extra} more",
                                point.files_changed.len(),
                                preview_names.join(", ")
                            )
                        } else {
                            format!(
                                "  {} file(s): {}",
                                point.files_changed.len(),
                                preview_names.join(", ")
                            )
                        }
                    };
                    let line2_spans = truncate_spans_display_width(
                        vec![Span::styled(files_detail, Style::default().fg(theme.muted))],
                        max_item_width,
                        theme,
                    );
                    ListItem::new(vec![Line::from(line1_spans), Line::from(line2_spans)])
                })
                .collect();
            let mut state = ListState::default().with_selected(Some(
                panel.selected_point.min(items.len().saturating_sub(1)),
            ));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                regions[1],
                &mut state,
            );
            frame.render_widget(
                Paragraph::new(
                    panel
                        .error
                        .as_deref()
                        .unwrap_or(if panel.loading.is_some() {
                            "Loading checkpoints... · Esc close"
                        } else {
                            "↑↓ select · PgUp/PgDn page · Enter choose mode · Esc close"
                        }),
                )
                .style(Style::default().fg(if panel.error.is_some() {
                    theme.warn
                } else {
                    theme.muted
                })),
                regions[2],
            );
        }
        RewindStep::SelectMode { selected_mode } => {
            let Some(point) = panel.points.get(panel.selected_point) else {
                return;
            };
            let short_id = point.checkpoint_id.get(..8).unwrap_or(&point.checkpoint_id);
            let mut summary_lines = vec![Line::from(vec![
                Span::styled("Prompt: ", Style::default().fg(theme.muted)),
                Span::raw(display_single_line(&point.prompt_preview)),
            ])];
            let files_text = if point.files_changed.is_empty() {
                "none in this turn (later turns may still be restored)".to_owned()
            } else {
                point
                    .files_changed
                    .iter()
                    .map(|f| display_single_line(f))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            summary_lines.push(Line::from(vec![
                Span::styled("Files: ", Style::default().fg(theme.muted)),
                Span::raw(files_text),
            ]));
            if !point.can_rewind_conversation {
                let reason = point
                    .conversation_block_reason
                    .as_deref()
                    .unwrap_or("Conversation rewind is unavailable across compaction.");
                summary_lines.push(Line::styled(
                    format!(
                        "Note: {}",
                        tars_app::permission::escape_untrusted_text(reason)
                    ),
                    Style::default().fg(theme.warn),
                ));
            }
            if let Some(err) = &panel.error {
                summary_lines.push(Line::styled(
                    tars_app::permission::escape_untrusted_text(err),
                    Style::default().fg(theme.err),
                ));
            }
            let summary_height =
                (summary_lines.len() as u16 + 1).min(area.height.saturating_sub(6));
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(summary_height),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!("Rewind · turn #{} ({short_id})", point.turn_seq)).style(
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                regions[0],
            );
            frame.render_widget(
                Paragraph::new(summary_lines).wrap(Wrap { trim: false }),
                regions[1],
            );
            let conv_enabled = point.can_rewind_conversation;
            let choices = [
                (
                    "Conversation + files (Both)",
                    "Roll back conversation Context and restore workspace files",
                    conv_enabled,
                ),
                (
                    "Conversation only",
                    "Roll back conversation Context; keep workspace files as-is",
                    conv_enabled,
                ),
                (
                    "Files only",
                    "Restore workspace files only; keep conversation Context",
                    true,
                ),
            ];
            let items: Vec<ListItem<'_>> = choices
                .iter()
                .map(|&(label, desc, enabled)| {
                    if enabled {
                        ListItem::new(vec![
                            Line::from(label),
                            Line::styled(format!("  {desc}"), Style::default().fg(theme.muted)),
                        ])
                    } else {
                        ListItem::new(vec![
                            Line::styled(
                                format!("{label}  [disabled]"),
                                Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                            ),
                            Line::styled(
                                format!("  {desc}"),
                                Style::default().fg(theme.muted).add_modifier(Modifier::DIM),
                            ),
                        ])
                    }
                })
                .collect();
            let mut state =
                ListState::default().with_selected(Some((*selected_mode).min(items.len() - 1)));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("❯ ")
                    .highlight_style(list_highlight_style(theme)),
                regions[2],
                &mut state,
            );
            let hint = if panel.busy {
                "Rewinding session… · Esc dismiss"
            } else {
                "↑↓ / j k select · Enter rewind · Esc back"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                regions[3],
            );
        }
        RewindStep::ConfirmForce { conflict_paths, .. } => {
            let regions = Layout::vertical([
                Constraint::Length(2),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new("Rewind conflict · manual edits detected")
                    .style(Style::default().fg(theme.warn).add_modifier(Modifier::BOLD)),
                regions[0],
            );
            let mut body = vec![
                Line::from(
                    "The following file(s) were modified externally after the last checkpoint:",
                ),
                Line::default(),
            ];
            for path in conflict_paths {
                body.push(Line::styled(
                    format!("  • {}", display_single_line(path)),
                    Style::default().fg(theme.err),
                ));
            }
            body.push(Line::default());
            body.push(Line::styled(
                "Force overwrite manually modified files? (y/Enter overwrite · n/Esc cancel)",
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ));
            if panel.busy {
                body.push(Line::default());
                body.push(Line::styled(
                    "Force rewinding…",
                    Style::default().fg(theme.muted),
                ));
            }
            frame.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), regions[1]);
            let hint = if panel.busy {
                "Force rewinding… · Esc dismiss"
            } else {
                "y / Enter overwrite · n / Esc cancel"
            };
            frame.render_widget(
                Paragraph::new(hint).style(Style::default().fg(theme.muted)),
                regions[2],
            );
        }
    }
}
