use super::chrome::{context_label, context_label_color};
use crate::app::layout::inset;
use crate::{app::layout::transcript_width, theme::Theme};
use ratatui::layout::Rect;
use tars_app::application::ContextUsage;

#[test]
fn content_column_fills_the_terminal_width() {
    assert_eq!(transcript_width(80), 76);
    assert_eq!(transcript_width(120), 116);
    assert_eq!(transcript_width(150), 146);

    let wide = inset(Rect::new(0, 0, 150, 40));
    assert_eq!((wide.x, wide.width), (2, 146));
    let narrow = inset(Rect::new(0, 0, 80, 24));
    assert_eq!((narrow.x, narrow.width), (2, 76));
    let offset = inset(Rect::new(10, 5, 150, 40));
    assert_eq!((offset.x, offset.y, offset.width), (12, 5, 146));
}

#[test]
fn context_label_reports_percent_estimate_and_auto_off() {
    let usage = ContextUsage {
        estimate_tokens: 126_000,
        context_window: Some(200_000),
        auto_compact: true,
        compact_threshold: 70,
    };
    assert_eq!(context_label(Some(usage)).unwrap(), "ctx 63% / 200k");
    let unknown = ContextUsage {
        context_window: None,
        ..usage
    };
    assert_eq!(context_label(Some(unknown)).unwrap(), "ctx ~126k");
    let off = ContextUsage {
        auto_compact: false,
        ..usage
    };
    assert_eq!(
        context_label(Some(off)).unwrap(),
        "ctx 63% / 200k · auto off"
    );
    assert_eq!(context_label(None), None);
}

#[test]
fn context_label_color_uses_warn_and_err_thresholds() {
    let dark = Theme::dark();
    let make = |estimate_tokens, context_window| ContextUsage {
        estimate_tokens,
        context_window,
        auto_compact: true,
        compact_threshold: 70,
    };
    assert_eq!(context_label_color(None, &dark), dark.muted);
    assert_eq!(
        context_label_color(Some(make(50_000, None)), &dark),
        dark.muted
    );
    assert_eq!(
        context_label_color(Some(make(79_000, Some(100_000))), &dark),
        dark.muted
    );
    assert_eq!(
        context_label_color(Some(make(80_000, Some(100_000))), &dark),
        dark.warn
    );
    assert_eq!(
        context_label_color(Some(make(94_000, Some(100_000))), &dark),
        dark.warn
    );
    assert_eq!(
        context_label_color(Some(make(95_000, Some(100_000))), &dark),
        dark.err
    );
    assert_eq!(
        context_label_color(Some(make(120_000, Some(100_000))), &dark),
        dark.err
    );
}

#[test]
fn composer_scroll_top_matches_textarea_recurrence() {
    use super::next_scroll_top;
    assert_eq!(next_scroll_top(0, 0, 3), 0);
    assert_eq!(next_scroll_top(0, 5, 3), 3);
    assert_eq!(next_scroll_top(3, 5, 3), 3);
    assert_eq!(next_scroll_top(3, 2, 3), 2);
    assert_eq!(next_scroll_top(0, 4, 0), 4);
}

#[test]
fn rendered_caret_lookup_strips_reverse_video() {
    use super::take_rendered_caret;
    use ratatui::{buffer::Buffer, layout::Rect, style::Modifier};
    let area = Rect::new(2, 3, 10, 2);
    let mut buf = Buffer::empty(Rect::new(0, 0, 20, 10));
    assert_eq!(take_rendered_caret(&mut buf, area), None);
    buf[(5, 4)].modifier.insert(Modifier::REVERSED);
    assert_eq!(take_rendered_caret(&mut buf, area), Some((5, 4)));
    assert!(!buf[(5, 4)].modifier.contains(Modifier::REVERSED));
    assert_eq!(take_rendered_caret(&mut buf, area), None);
}
