use super::{
    App, Drawer, Size, Theme, display_single_line, list_highlight_style,
    truncate_spans_display_width,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

pub(super) fn draw_skills(
    frame: &mut Frame,
    drawer: &mut Drawer,
    app: &App,
    query: &str,
    selected: usize,
    theme: &Theme,
) {
    let skills = app.matching_skills(query);
    let badges = app.skill_badges(&skills);
    let selected = selected.min(skills.len().saturating_sub(1));
    let accent = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let muted = Style::default().fg(theme.muted);
    let mut lines = Vec::new();
    let mut headers = Vec::new();
    let mut active = 0;
    let width = usize::from(drawer.available().width.min(104));
    let column = skills
        .iter()
        .map(|s| s.name.len())
        .max()
        .unwrap_or(0)
        .min(width / 3);
    for group in skills.chunk_by(|a, b| a.source_root == b.source_root) {
        headers.push(lines.len());
        let count = format!("  ·  {}", group.len());
        lines.push(Line::styled(
            format!(
                "{}{count}",
                app.skill_source(&group[0], width.saturating_sub(count.chars().count()))
            ),
            muted,
        ));
        for skill in group {
            let index = lines.len() - headers.len();
            let current = index == selected;
            if current {
                active = lines.len();
            }
            let spans = vec![
                Span::raw(if current { "❯ " } else { "  " }),
                Span::raw(format!("${:<column$}", skill.name)),
                Span::styled(badges[index].clone(), accent),
                Span::styled(
                    format!("  {}", display_single_line(&skill.description)),
                    muted,
                ),
            ];
            let line = Line::from(truncate_spans_display_width(spans, width, theme));
            lines.push(if current {
                line.style(list_highlight_style(theme))
            } else {
                line
            });
        }
    }
    if skills.is_empty() {
        lines.push(Line::styled(
            if !query.is_empty() {
                "No matching skills"
            } else if app
                .entries
                .get(app.selected)
                .is_none_or(|e| e.session.is_none())
            {
                "Open a session to browse skills"
            } else {
                "No skills available in this session"
            },
            muted,
        ));
    }
    let area = drawer.place(frame, Size::List(lines.len()));
    let [title, body, hint] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let heading = format!("Skills  ·  {}", skills.len());
    frame.render_widget(Paragraph::new(Line::styled(heading, accent)), title);
    let height = usize::from(body.height);
    let mut start = (active + 1).saturating_sub(height);
    // Never show the tail of the previous group without its heading.
    if start > 0 && !headers.contains(&start) && headers.contains(&(start + 1)) {
        start += 1;
    }
    if height >= 2
        && start > 0
        && !headers.contains(&start)
        && !headers.contains(&(start + 1))
        && let Some(&header) = headers.iter().rev().find(|&&h| h < start)
    {
        lines[start] = lines[header].clone();
    }
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(start)
                .take(height)
                .collect::<Vec<_>>(),
        ),
        body,
    );
    let off = skills
        .get(selected)
        .is_some_and(|s| app.disabled_skills().contains(&s.name));
    let help = if skills.is_empty() {
        "Esc back"
    } else if off {
        "Ctrl+T enable · → details · Esc back"
    } else if area.width < 48 {
        "Ctrl+T disable · ↵ insert · → details"
    } else if area.width >= 78 {
        "↑↓ select · Ctrl+P/N source · Ctrl+T disable · ↵ insert · → details · Esc"
    } else {
        "Ctrl+P/N source · Ctrl+T disable · ↵ insert · → details"
    };
    frame.render_widget(Paragraph::new(help).style(muted), hint);
}
