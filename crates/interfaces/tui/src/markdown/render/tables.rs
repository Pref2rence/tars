use super::{Renderer, TableState, push_merged_span, wrap_styled_line_impl};
use crate::theme::Theme;
use pulldown_cmark::Alignment;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

impl<'a> Renderer<'a> {
    pub(super) fn render_table(&mut self, table: TableState) {
        let num_cols = table
            .alignments
            .len()
            .max(table.headers.len())
            .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
        if num_cols == 0 {
            return;
        }

        let (first_prefix, cont_prefix) = self.take_line_prefixes();
        let prefix_w: usize = cont_prefix.iter().map(Span::width).sum();
        let avail = self.width.saturating_sub(prefix_w).max(1);

        let overhead = num_cols * 3 + 1;
        let min_box_width = overhead + num_cols;

        if avail >= 20 && avail >= min_box_width {
            self.render_boxed_table(table, num_cols, avail, &first_prefix, &cont_prefix);
        } else {
            self.render_stacked_table(table, num_cols, avail, &first_prefix, &cont_prefix);
        }
    }

    fn render_boxed_table(
        &mut self,
        table: TableState,
        num_cols: usize,
        avail: usize,
        first_prefix: &[Span<'static>],
        cont_prefix: &[Span<'static>],
    ) {
        let mut natural = vec![1usize; num_cols];
        let mut min_widths = vec![1usize; num_cols];
        for (c, cell) in table.headers.iter().enumerate() {
            let w: usize = cell.iter().map(Span::width).sum();
            natural[c] = natural[c].max(w);
            let max_word = cell
                .iter()
                .flat_map(|s| s.content.split_whitespace())
                .map(UnicodeWidthStr::width)
                .max()
                .unwrap_or(1);
            min_widths[c] = min_widths[c].max(max_word).min(natural[c]);
        }
        for row in &table.rows {
            for (c, cell) in row.iter().enumerate() {
                let w: usize = cell.iter().map(Span::width).sum();
                natural[c] = natural[c].max(w);
            }
        }

        let avail_content = avail.saturating_sub(num_cols * 3 + 1);
        let total_natural: usize = natural.iter().sum();
        let col_widths = if total_natural <= avail_content {
            natural
        } else {
            let min_sum: usize = min_widths.iter().sum();
            let base = if min_sum.saturating_mul(2) <= avail_content {
                min_widths
            } else {
                vec![1usize; num_cols]
            };
            let mut widths = base.clone();
            let mut remaining = avail_content.saturating_sub(base.iter().sum::<usize>());
            let total_excess: usize = natural
                .iter()
                .zip(base.iter())
                .map(|(&n, &b)| n.saturating_sub(b))
                .sum();
            for (c, &nat) in natural.iter().enumerate() {
                let excess = nat.saturating_sub(base[c]);
                let target_extra = if total_excess == 0 {
                    0
                } else {
                    ((excess as u128 * remaining as u128) / total_excess as u128) as usize
                };
                let extra = target_extra.min(excess);
                widths[c] += extra;
            }
            remaining = avail_content.saturating_sub(widths.iter().sum::<usize>());
            while remaining > 0 {
                let mut best: Option<(usize, usize)> = None;
                for (c, &nat) in natural.iter().enumerate() {
                    let deficit = nat.saturating_sub(widths[c]);
                    if deficit > 0 && best.is_none_or(|(_, d)| deficit > d) {
                        best = Some((c, deficit));
                    }
                }
                let Some((c, _)) = best else { break };
                widths[c] += 1;
                remaining -= 1;
            }
            widths
        };

        let mut used_first = false;
        let mut next_prefix = || -> Vec<Span<'static>> {
            if !used_first {
                used_first = true;
                first_prefix.to_vec()
            } else {
                cont_prefix.to_vec()
            }
        };

        // Top border
        self.out.push(table_border_line(
            &next_prefix(),
            '┌',
            '┬',
            '┐',
            &col_widths,
            self.theme,
        ));

        // Header row
        if !table.headers.is_empty() {
            let header_cells: Vec<Vec<Span<'static>>> = (0..num_cols)
                .map(|c| {
                    table
                        .headers
                        .get(c)
                        .map(|spans| {
                            spans
                                .iter()
                                .map(|s| {
                                    Span::styled(
                                        s.content.clone(),
                                        s.style.add_modifier(Modifier::BOLD),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect();
            self.push_boxed_table_row(
                &header_cells,
                &col_widths,
                &table.alignments,
                &mut next_prefix,
            );
            if !table.rows.is_empty() {
                self.out.push(table_border_line(
                    &next_prefix(),
                    '├',
                    '┼',
                    '┤',
                    &col_widths,
                    self.theme,
                ));
            }
        }

        // Body rows
        for row in &table.rows {
            let row_empty = row
                .iter()
                .all(|cell| cell.iter().all(|s| s.content.trim().is_empty()));
            if row_empty {
                continue;
            }
            self.push_boxed_table_row(row, &col_widths, &table.alignments, &mut next_prefix);
        }

        // Bottom border
        self.out.push(table_border_line(
            &next_prefix(),
            '└',
            '┴',
            '┘',
            &col_widths,
            self.theme,
        ));
    }

    fn push_boxed_table_row<F>(
        &mut self,
        row: &[Vec<Span<'static>>],
        col_widths: &[usize],
        alignments: &[Alignment],
        next_prefix: &mut F,
    ) where
        F: FnMut() -> Vec<Span<'static>>,
    {
        let wrapped_cols: Vec<Vec<Line<'static>>> = col_widths
            .iter()
            .enumerate()
            .map(|(c, &w)| {
                let cell_spans = row.get(c).cloned().unwrap_or_default();
                if cell_spans.is_empty() {
                    vec![Line::default()]
                } else {
                    wrap_styled_line_impl(Line::from(cell_spans), w, &[], true)
                }
            })
            .collect();
        let row_height = wrapped_cols.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let border_style = Style::default().fg(self.theme.muted);

        for line_idx in 0..row_height {
            let mut spans = next_prefix();
            spans.push(Span::styled("│", border_style));
            for (c, &col_w) in col_widths.iter().enumerate() {
                spans.push(Span::raw(" "));
                let cell_line = wrapped_cols[c].get(line_idx);
                let cell_w = cell_line.map_or(0, Line::width);
                let pad = col_w.saturating_sub(cell_w);
                let align = alignments.get(c).copied().unwrap_or(Alignment::None);
                let (left_pad, right_pad) = match align {
                    Alignment::Right => (pad, 0),
                    Alignment::Center => (pad / 2, pad - pad / 2),
                    Alignment::None | Alignment::Left => (0, pad),
                };
                if left_pad > 0 {
                    spans.push(Span::raw(" ".repeat(left_pad)));
                }
                if let Some(cl) = cell_line {
                    for s in &cl.spans {
                        push_merged_span(&mut spans, &s.content, s.style);
                    }
                }
                if right_pad > 0 {
                    spans.push(Span::raw(" ".repeat(right_pad)));
                }
                spans.push(Span::raw(" "));
                spans.push(Span::styled("│", border_style));
            }
            self.out.push(Line::from(spans));
        }
    }

    fn render_stacked_table(
        &mut self,
        table: TableState,
        num_cols: usize,
        avail: usize,
        first_prefix: &[Span<'static>],
        cont_prefix: &[Span<'static>],
    ) {
        let mut used_first = false;
        let emit_wrapped =
            |line: Line<'static>, out: &mut Vec<Line<'static>>, used_first: &mut bool| {
                let prefix = if !*used_first {
                    *used_first = true;
                    first_prefix
                } else {
                    cont_prefix
                };
                let mut combined = prefix.to_vec();
                for s in line.spans {
                    push_merged_span(&mut combined, &s.content, s.style);
                }
                out.extend(wrap_styled_line_impl(
                    Line::from(combined),
                    self.width,
                    cont_prefix,
                    true,
                ));
            };

        if table.rows.is_empty() {
            for c in 0..num_cols {
                if let Some(cell) = table.headers.get(c)
                    && !cell.is_empty()
                {
                    let bold_spans: Vec<Span<'static>> = cell
                        .iter()
                        .map(|s| {
                            Span::styled(s.content.clone(), s.style.add_modifier(Modifier::BOLD))
                        })
                        .collect();
                    emit_wrapped(Line::from(bold_spans), &mut self.out, &mut used_first);
                }
            }
            return;
        }

        for (row_idx, row) in table.rows.iter().enumerate() {
            if row_idx > 0 {
                let div_len = avail.clamp(1, 3);
                let mut div = if !used_first {
                    used_first = true;
                    first_prefix.to_vec()
                } else {
                    cont_prefix.to_vec()
                };
                div.push(Span::styled(
                    "─".repeat(div_len),
                    Style::default().fg(self.theme.muted),
                ));
                self.out.push(Line::from(div));
            }
            for c in 0..num_cols {
                let mut line_spans = Vec::new();
                if let Some(header) = table.headers.get(c)
                    && !header.is_empty()
                {
                    for s in header {
                        push_merged_span(
                            &mut line_spans,
                            &s.content,
                            s.style.fg(self.theme.muted).add_modifier(Modifier::BOLD),
                        );
                    }
                    push_merged_span(&mut line_spans, ": ", Style::default().fg(self.theme.muted));
                }
                if let Some(cell) = row.get(c) {
                    for s in cell {
                        push_merged_span(&mut line_spans, &s.content, s.style);
                    }
                }
                if !line_spans.is_empty() {
                    emit_wrapped(Line::from(line_spans), &mut self.out, &mut used_first);
                }
            }
        }
    }
}

fn table_border_line(
    prefix: &[Span<'static>],
    left: char,
    mid: char,
    right: char,
    col_widths: &[usize],
    theme: &Theme,
) -> Line<'static> {
    let mut border = String::new();
    border.push(left);
    for (idx, &w) in col_widths.iter().enumerate() {
        if idx > 0 {
            border.push(mid);
        }
        for _ in 0..(w + 2) {
            border.push('─');
        }
    }
    border.push(right);
    let mut spans = prefix.to_vec();
    spans.push(Span::styled(border, Style::default().fg(theme.muted)));
    Line::from(spans)
}
