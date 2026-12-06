use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) fn push_merged_span(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    spans.push(Span::styled(text.to_owned(), style));
}

/// Wrap a styled [`Line<'static>`] by grapheme display width, prepending
/// `continuation_prefix` to wrapped continuation lines.
pub(crate) fn wrap_styled_line(
    line: Line<'static>,
    width: usize,
    continuation_prefix: &[Span<'static>],
) -> Vec<Line<'static>> {
    wrap_styled_line_impl(line, width, continuation_prefix, true)
}

struct WrapUnit {
    pieces: Vec<(String, Style)>,
    width: usize,
    is_whitespace: bool,
}

pub(super) fn wrap_styled_line_impl(
    line: Line<'static>,
    width: usize,
    continuation_prefix: &[Span<'static>],
    word_wrap: bool,
) -> Vec<Line<'static>> {
    let max_width = width.max(1);
    if line.spans.is_empty() || line.spans.iter().all(|s| s.content.is_empty()) {
        return vec![line];
    }

    let prefix_width: usize = continuation_prefix.iter().map(Span::width).sum();
    let apply_prefix = prefix_width > 0 && prefix_width < max_width;

    if !word_wrap {
        return wrap_by_grapheme(
            line.spans,
            max_width,
            continuation_prefix,
            prefix_width,
            apply_prefix,
        );
    }

    // Group contiguous non-whitespace graphemes into word units across style runs
    // so styled inline spans like `**hello**world` stay intact on a single wrap unit.
    let mut units: Vec<WrapUnit> = Vec::new();
    let mut current_word: Vec<(String, Style)> = Vec::new();
    let mut current_word_w = 0usize;

    for span in line.spans {
        let style = span.style;
        for grapheme in span.content.graphemes(true) {
            let gw = grapheme.width();
            if grapheme.chars().all(char::is_whitespace) {
                if !current_word.is_empty() {
                    units.push(WrapUnit {
                        pieces: std::mem::take(&mut current_word),
                        width: current_word_w,
                        is_whitespace: false,
                    });
                    current_word_w = 0;
                }
                units.push(WrapUnit {
                    pieces: vec![(grapheme.to_owned(), style)],
                    width: gw,
                    is_whitespace: true,
                });
            } else {
                push_piece(&mut current_word, grapheme, style);
                current_word_w += gw;
            }
        }
    }
    if !current_word.is_empty() {
        units.push(WrapUnit {
            pieces: current_word,
            width: current_word_w,
            is_whitespace: false,
        });
    }

    let mut out = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_col = 0usize;
    let mut has_content = false;

    for unit in units {
        if !has_content || cur_col + unit.width <= max_width {
            if !has_content && unit.width > max_width {
                // Single unit exceeds max_width even on an empty line: split by grapheme.
                wrap_oversized_pieces(
                    &unit.pieces,
                    max_width,
                    continuation_prefix,
                    prefix_width,
                    apply_prefix,
                    &mut out,
                    &mut cur_spans,
                    &mut cur_col,
                    &mut has_content,
                );
            } else {
                for (text, style) in &unit.pieces {
                    push_merged_span(&mut cur_spans, text, *style);
                }
                cur_col += unit.width;
                has_content = true;
            }
            continue;
        }

        // Current line has content and unit would overflow.
        out.push(Line::from(std::mem::take(&mut cur_spans)));
        start_continuation_line(
            continuation_prefix,
            prefix_width,
            apply_prefix,
            &mut cur_spans,
            &mut cur_col,
            &mut has_content,
        );

        if unit.is_whitespace {
            // Drop the single breaking whitespace at the wrap boundary.
            continue;
        }

        if cur_col + unit.width <= max_width {
            for (text, style) in &unit.pieces {
                push_merged_span(&mut cur_spans, text, *style);
            }
            cur_col += unit.width;
            has_content = true;
        } else {
            wrap_oversized_pieces(
                &unit.pieces,
                max_width,
                continuation_prefix,
                prefix_width,
                apply_prefix,
                &mut out,
                &mut cur_spans,
                &mut cur_col,
                &mut has_content,
            );
        }
    }

    if has_content || out.is_empty() {
        out.push(Line::from(cur_spans));
    }
    out
}

fn wrap_by_grapheme(
    spans: Vec<Span<'static>>,
    max_width: usize,
    continuation_prefix: &[Span<'static>],
    prefix_width: usize,
    apply_prefix: bool,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_col = 0usize;
    let mut has_content = false;

    for span in spans {
        let style = span.style;
        for grapheme in span.content.graphemes(true) {
            let gw = grapheme.width();
            if has_content && cur_col + gw > max_width {
                out.push(Line::from(std::mem::take(&mut cur_spans)));
                start_continuation_line(
                    continuation_prefix,
                    prefix_width,
                    apply_prefix,
                    &mut cur_spans,
                    &mut cur_col,
                    &mut has_content,
                );
            }
            push_merged_span(&mut cur_spans, grapheme, style);
            cur_col += gw;
            has_content = true;
        }
    }

    if has_content || out.is_empty() {
        out.push(Line::from(cur_spans));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn wrap_oversized_pieces(
    pieces: &[(String, Style)],
    max_width: usize,
    continuation_prefix: &[Span<'static>],
    prefix_width: usize,
    apply_prefix: bool,
    out: &mut Vec<Line<'static>>,
    cur_spans: &mut Vec<Span<'static>>,
    cur_col: &mut usize,
    has_content: &mut bool,
) {
    for (text, style) in pieces {
        for grapheme in text.graphemes(true) {
            let gw = grapheme.width();
            if *has_content && *cur_col + gw > max_width {
                out.push(Line::from(std::mem::take(cur_spans)));
                start_continuation_line(
                    continuation_prefix,
                    prefix_width,
                    apply_prefix,
                    cur_spans,
                    cur_col,
                    has_content,
                );
            }
            push_merged_span(cur_spans, grapheme, *style);
            *cur_col += gw;
            *has_content = true;
        }
    }
}

fn start_continuation_line(
    continuation_prefix: &[Span<'static>],
    prefix_width: usize,
    apply_prefix: bool,
    cur_spans: &mut Vec<Span<'static>>,
    cur_col: &mut usize,
    has_content: &mut bool,
) {
    if apply_prefix {
        cur_spans.extend(continuation_prefix.iter().cloned());
        *cur_col = prefix_width;
    } else {
        *cur_col = 0;
    }
    *has_content = false;
}

fn push_piece(pieces: &mut Vec<(String, Style)>, text: &str, style: Style) {
    if let Some((last_text, last_style)) = pieces.last_mut()
        && *last_style == style
    {
        last_text.push_str(text);
        return;
    }
    pieces.push((text.to_owned(), style));
}
