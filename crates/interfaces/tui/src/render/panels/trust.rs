use crate::app::App;
use crate::text::wrapped_hint_rows;
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Clear, Paragraph, Wrap},
};

use super::cards::inline_card_block;

pub(in super::super) fn workspace_rules_trust(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(prompt) = entry.workspace_rules_trust.as_ref() else {
        return;
    };
    let compact = area.width.saturating_sub(2) < 48;
    let card_title = if prompt.has_outside_sandbox {
        " OUTSIDE SANDBOX · Workspace Rules "
    } else {
        " Workspace Rules "
    };
    let mut header_lines = vec![
        Line::styled(
            "Trust workspace command allow rules?",
            Style::default()
                .fg(if prompt.has_outside_sandbox {
                    theme.err
                } else {
                    theme.accent
                })
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!(
                "File: {}",
                tars_governance::escape_untrusted_text(&prompt.file_path.display().to_string())
            ),
            Style::default().fg(theme.muted),
        ),
    ];
    if prompt.has_outside_sandbox {
        let warning = if compact {
            "WARNING: [OUTSIDE SANDBOX]"
        } else {
            "WARNING: [OUTSIDE SANDBOX] rules allow execution outside the sandbox without prompting."
        };
        header_lines.push(Line::styled(
            warning,
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        ));
    }
    if !compact {
        header_lines.push(Line::from(
            "Pending allow rules (currently ignored; deny/ask rules are already active):",
        ));
    }
    render_workspace_trust_prompt(
        frame,
        app,
        area,
        card_title,
        prompt.has_outside_sandbox,
        true,
        header_lines,
        &prompt.body_lines,
        prompt.scroll,
        theme,
    );
}

pub(in super::super) fn workspace_agents_trust(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(prompt) = entry.workspace_agents_trust.as_ref() else {
        return;
    };
    let compact = area.width.saturating_sub(2) < 48;
    let card_title = if prompt.has_replace_all {
        " REPLACE ALL · Workspace Agents "
    } else {
        " Workspace Agents "
    };
    let mut header_lines = vec![
        Line::styled(
            "Trust workspace agent presets?",
            Style::default()
                .fg(if prompt.has_replace_all {
                    theme.err
                } else {
                    theme.accent
                })
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!(
                "Directory: {}",
                tars_governance::escape_untrusted_text(&prompt.agents_dir.display().to_string())
            ),
            Style::default().fg(theme.muted),
        ),
    ];
    if prompt.has_replace_all {
        let warning = if compact {
            "WARNING: [REPLACE ALL SYSTEM PROMPT]"
        } else {
            "WARNING: [REPLACE ALL SYSTEM PROMPT] replaces BASE_HOST_CONTRACT on entry agents (Rust sandbox/governance unchanged)."
        };
        header_lines.push(Line::styled(
            warning,
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        ));
    }
    if !compact {
        header_lines.push(Line::from(
            "Pending workspace presets from .tars/agents/*.md (currently excluded):",
        ));
    }
    render_workspace_trust_prompt(
        frame,
        app,
        area,
        card_title,
        prompt.has_replace_all,
        true,
        header_lines,
        &prompt.body_lines,
        prompt.scroll,
        theme,
    );
}

pub(in super::super) fn workspace_config_trust(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(prompt) = entry.workspace_config_trust.as_ref() else {
        return;
    };
    let compact = area.width.saturating_sub(2) < 48;
    let is_invalid = prompt.error_reason.is_some();
    let card_title = if is_invalid {
        " INVALID · Workspace Config "
    } else {
        " Workspace Config "
    };
    let title_line = if is_invalid {
        "Invalid workspace .tars/workspace.toml"
    } else {
        "Trust workspace config (.tars/workspace.toml)?"
    };
    let mut header_lines = vec![
        Line::styled(
            title_line,
            Style::default()
                .fg(if is_invalid { theme.err } else { theme.accent })
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!(
                "File: {}",
                tars_governance::escape_untrusted_text(&prompt.file_path.display().to_string())
            ),
            Style::default().fg(theme.muted),
        ),
    ];
    if is_invalid {
        let warning = if compact {
            "WARNING: invalid .tars/workspace.toml"
        } else {
            "WARNING: invalid or unsafe .tars/workspace.toml; ignored and cannot be trusted."
        };
        header_lines.push(Line::styled(
            warning,
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        ));
    } else if !compact {
        header_lines.push(Line::from(
            "Pending workspace defaults from .tars/workspace.toml (inactive until trusted):",
        ));
    }
    render_workspace_trust_prompt(
        frame,
        app,
        area,
        card_title,
        is_invalid,
        !is_invalid,
        header_lines,
        &prompt.body_lines,
        prompt.scroll,
        theme,
    );
}

pub(in super::super) fn workspace_mcp_trust(
    frame: &mut Frame<'_>,
    app: &App,
    entry: &crate::app::Entry,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Clear, area);
    let Some(prompt) = entry.workspace_mcp_trust.as_ref() else {
        return;
    };
    let compact = area.width.saturating_sub(2) < 48;
    let is_malformed = prompt.malformed_reason.is_some();
    let card_title = if is_malformed {
        " INVALID · Workspace MCP "
    } else {
        " Workspace MCP "
    };
    let title_line = if is_malformed {
        "Invalid workspace .tars/mcp.json"
    } else {
        "Trust workspace MCP servers?"
    };
    let mut header_lines = vec![
        Line::styled(
            title_line,
            Style::default()
                .fg(if is_malformed {
                    theme.err
                } else {
                    theme.accent
                })
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!(
                "File: {}",
                tars_governance::escape_untrusted_text(&prompt.file_path.display().to_string())
            ),
            Style::default().fg(theme.muted),
        ),
    ];
    if is_malformed {
        let warning = if compact {
            "WARNING: malformed .tars/mcp.json"
        } else {
            "WARNING: malformed or unsafe .tars/mcp.json; zero servers started and cannot be trusted."
        };
        header_lines.push(Line::styled(
            warning,
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        ));
    } else if !compact {
        header_lines.push(Line::from(
            "Pending MCP servers from .tars/mcp.json (unstarted until trusted; ${VAR} not expanded):",
        ));
    }
    render_workspace_trust_prompt(
        frame,
        app,
        area,
        card_title,
        is_malformed,
        !is_malformed,
        header_lines,
        &prompt.body_lines,
        prompt.scroll,
        theme,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_workspace_trust_prompt(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    card_title: &str,
    outside_sandbox: bool,
    can_trust: bool,
    header_lines: Vec<Line<'_>>,
    body_lines: &[crate::app::WorkspaceTrustLine],
    scroll: usize,
    theme: &Theme,
) {
    use crate::app::WorkspaceTrustLineKind;

    let outer_block = inline_card_block(card_title, outside_sandbox, area.width, theme);
    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let compact = inner.width < 48;
    let hint = if !can_trust {
        if compact {
            "Esc · ↑↓"
        } else {
            "Invalid JSON · n / Esc / Ctrl-C close · ↑↓ PgUp PgDn scroll"
        }
    } else if compact {
        "y/Enter · n/Esc · ↑↓"
    } else {
        "Enter / y trust · n / Esc / Ctrl-C decline · ↑↓ PgUp PgDn scroll"
    };
    let hint_height =
        wrapped_hint_rows(hint, inner.width).min(inner.height.saturating_sub(2).max(1));
    let max_header = inner.height.saturating_sub(hint_height + 1).max(1);
    let header_len = (header_lines.len() as u16).min(max_header);

    let regions = Layout::vertical([
        Constraint::Length(header_len),
        Constraint::Min(1),
        Constraint::Length(hint_height),
    ])
    .split(inner);

    frame.render_widget(Paragraph::new(header_lines), regions[0]);

    let body_height = usize::from(regions[1].height);
    let scroll = scroll.min(body_lines.len().saturating_sub(body_height));
    let visible: Vec<Line> = body_lines
        .iter()
        .skip(scroll)
        .take(body_height)
        .map(|line| {
            let style = match line.kind {
                WorkspaceTrustLineKind::Plain => Style::default(),
                WorkspaceTrustLineKind::Rule => Style::default().fg(theme.accent),
                WorkspaceTrustLineKind::RuleOutsideSandbox => {
                    Style::default().fg(theme.err).add_modifier(Modifier::BOLD)
                }
                WorkspaceTrustLineKind::Heading => {
                    Style::default().fg(theme.warn).add_modifier(Modifier::BOLD)
                }
                WorkspaceTrustLineKind::DiffAdd => Style::default().fg(theme.diff_add),
                WorkspaceTrustLineKind::DiffRemove => Style::default().fg(theme.diff_del),
                WorkspaceTrustLineKind::DiffHunk => Style::default().fg(theme.diff_hunk),
            };
            Line::styled(line.text.as_str(), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(visible), regions[1]);

    let hint_style = if app.is_workspace_trust_guarded() {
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
