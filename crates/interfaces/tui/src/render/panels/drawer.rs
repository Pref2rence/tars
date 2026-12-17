//! Bottom-anchored command panels. Lay out at the final size even during
//! motion so wrapping, field selection and scroll positions stay stable.
use crate::app::layout::content_notice_lines_and_height;
use crate::app::{App, Panel};
use crate::theme::Theme;
use ratatui::{
    Frame,
    buffer::Cell,
    layout::Rect,
    widgets::{Clear, Paragraph},
};

pub(super) enum Size {
    Commands(usize),
    List(usize),
    Document(usize),
    Form,
}

pub(super) struct Drawer {
    available: Rect,
    progress: f32,
    slide: Option<(Rect, Vec<Cell>)>,
}

impl Drawer {
    pub(super) fn available(&self) -> Rect {
        self.available
    }

    pub(super) fn place(&mut self, frame: &mut Frame<'_>, size: Size) -> Rect {
        let screen = frame.area().height;
        let area = self.available;
        let (rows, width) = match size {
            Size::Commands(n) => {
                let limit = area.height.saturating_sub(2).clamp(1, 12);
                let items = if n == 0 && area.width < 33 {
                    2
                } else {
                    n.clamp(1, usize::from(limit)) as u16
                };
                (items + 1, 104)
            }
            Size::List(n) => (
                u16::try_from(n.saturating_add(3))
                    .unwrap_or(u16::MAX)
                    .min((screen.saturating_mul(2) / 5).max(6)),
                104,
            ),
            Size::Document(n) => (
                u16::try_from(n.saturating_add(2))
                    .unwrap_or(u16::MAX)
                    .min((screen.saturating_mul(2) / 3).max(10)),
                area.width,
            ),
            Size::Form => ((screen.saturating_mul(2) / 3).max(18), area.width),
        };
        let height = rows.min(area.height);
        let band = Rect {
            y: area.bottom() - height,
            height,
            ..area
        };
        let offset = ((1.0 - self.progress) * f32::from(height.saturating_sub(1))).round() as u16;
        if offset > 0 {
            let hidden = Rect {
                height: offset,
                ..band
            };
            let buf = frame.buffer_mut();
            let original = hidden.positions().map(|p| buf[p].clone()).collect();
            self.slide = Some((hidden, original));
        }
        frame.render_widget(Clear, band);
        Rect {
            width: width.min(band.width),
            ..band
        }
    }

    fn finish(self, frame: &mut Frame<'_>) {
        let Some((hidden, original)) = self.slide else {
            return;
        };
        let buf = frame.buffer_mut();
        // Move rows down from the bottom, clipping at the composer.
        for y in (hidden.bottom()..self.available.bottom()).rev() {
            let from = buf.index_of(hidden.x, y - hidden.height);
            let to = buf.index_of(hidden.x, y);
            let (above, below) = buf.content.split_at_mut(to);
            let len = usize::from(hidden.width);
            below[..len].swap_with_slice(&mut above[from..from + len]);
        }
        for (p, cell) in hidden.positions().zip(original) {
            buf[p] = cell;
        }
    }
}

pub(in crate::render) fn show(
    frame: &mut Frame<'_>,
    app: &App,
    panel: &Panel,
    area: Rect,
    theme: &Theme,
    progress: f32,
) {
    let (notices, h) = content_notice_lines_and_height(
        app,
        app.entries.get(app.selected),
        area.width,
        area.height,
        frame.area().height,
        theme,
    );
    let h = h.min(area.height.saturating_sub(10)).min(2);
    let available = Rect {
        height: area.height - h,
        ..area
    };
    let mut drawer = Drawer {
        available,
        progress,
        slide: None,
    };
    super::draw(frame, app, panel, &mut drawer, theme);
    drawer.finish(frame);
    if h > 0 {
        let rect = Rect {
            y: available.bottom(),
            height: h,
            ..area
        };
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(notices), rect);
    }
}
