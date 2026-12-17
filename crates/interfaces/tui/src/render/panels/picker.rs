use super::{list_highlight_style, render_panel_header};
use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph},
};

use super::drawer::{Drawer, Size};
pub(super) fn quick_choices(
    frame: &mut Frame<'_>,
    drawer: &mut Drawer,
    theme: &Theme,
    title: &str,
    items: Vec<ListItem<'_>>,
    selected: usize,
) {
    let area = drawer.place(frame, Size::List(items.len()));
    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);
    render_panel_header(
        frame,
        Line::styled(
            title.to_owned(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        rows[0],
        theme,
    );
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol("❯ ")
            .highlight_style(list_highlight_style(theme)),
        rows[1],
        &mut ListState::default().with_selected(Some(selected)),
    );
    let hint = if area.width < 36 {
        "↑↓ · Enter · Esc"
    } else {
        "↑↓ select · Enter choose · Esc back"
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(theme.muted)),
        rows[2],
    );
}
