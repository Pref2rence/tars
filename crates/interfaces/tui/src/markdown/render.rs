//! GFM Markdown renderer producing wrapped [`Line<'static>`] output for
//! `tars-tui` transcript rows and detail panels.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use super::highlight::{highlight_code, sanitize_single_line, sanitize_text};
use crate::theme::Theme;

#[derive(Clone)]
enum PrefixFrame {
    BlockQuote,
    ListItem {
        is_ordered: bool,
        marker_spans: Vec<Span<'static>>,
        indent_spaces: usize,
        marker_pending: bool,
    },
}

#[derive(Clone)]
struct ListContext {
    next_index: Option<u64>,
    depth: usize,
}

struct LinkState {
    dest_url: String,
    spans: Vec<Span<'static>>,
    plain_text: String,
}

pub(super) struct TableState {
    alignments: Vec<Alignment>,
    headers: Vec<Vec<Span<'static>>>,
    rows: Vec<Vec<Vec<Span<'static>>>>,
    current_row: Vec<Vec<Span<'static>>>,
    current_cell: Vec<Span<'static>>,
    in_head: bool,
    in_cell: bool,
}

pub(super) struct Renderer<'a> {
    pub(super) width: usize,
    pub(super) theme: &'a Theme,
    pub(super) out: Vec<Line<'static>>,
    inline_spans: Vec<Span<'static>>,
    style_stack: Vec<Style>,
    prefix_stack: Vec<PrefixFrame>,
    list_stack: Vec<ListContext>,
    link: Option<LinkState>,
    image_dest: Option<String>,
    image_alt: String,
    in_code_block: bool,
    code_lang: String,
    code_buf: String,
    table: Option<TableState>,
    need_blank_line: bool,
}

impl<'a> Renderer<'a> {
    fn new(width: u16, theme: &'a Theme) -> Self {
        Self {
            width: usize::from(width.max(1)),
            theme,
            out: Vec::new(),
            inline_spans: Vec::new(),
            style_stack: vec![Style::default()],
            prefix_stack: Vec::new(),
            list_stack: Vec::new(),
            link: None,
            image_dest: None,
            image_alt: String::new(),
            in_code_block: false,
            code_lang: String::new(),
            code_buf: String::new(),
            table: None,
            need_blank_line: false,
        }
    }

    fn current_style(&self) -> Style {
        self.style_stack.last().copied().unwrap_or_default()
    }

    pub(super) fn push_span(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        if let Some(table) = &mut self.table
            && table.in_cell
            && self.link.is_none()
        {
            push_merged_span(&mut table.current_cell, text, style);
            return;
        }
        if let Some(link) = &mut self.link {
            link.plain_text.push_str(text);
            push_merged_span(&mut link.spans, text, style);
            return;
        }
        push_merged_span(&mut self.inline_spans, text, style);
    }

    fn active_blockquote_prefix(&self) -> Vec<Span<'static>> {
        let mut prefix = Vec::new();
        for frame in &self.prefix_stack {
            match frame {
                PrefixFrame::BlockQuote => {
                    prefix.push(Span::styled("│ ", Style::default().fg(self.theme.muted)));
                }
                PrefixFrame::ListItem { indent_spaces, .. } => {
                    if *indent_spaces > 0 {
                        prefix.push(Span::raw(" ".repeat(*indent_spaces)));
                    }
                }
            }
        }
        prefix
    }

    pub(super) fn emit_blank_separator_if_needed(&mut self) {
        if !self.need_blank_line || self.out.is_empty() {
            self.need_blank_line = false;
            return;
        }
        self.need_blank_line = false;
        let prefix = self.active_blockquote_prefix();
        if prefix.is_empty() {
            self.out.push(Line::default());
        } else {
            self.out.push(Line::from(prefix));
        }
    }

    pub(super) fn take_line_prefixes(&mut self) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let mut first = Vec::new();
        let mut cont = Vec::new();
        for frame in &mut self.prefix_stack {
            match frame {
                PrefixFrame::BlockQuote => {
                    let bar = Span::styled("│ ", Style::default().fg(self.theme.muted));
                    first.push(bar.clone());
                    cont.push(bar);
                }
                PrefixFrame::ListItem {
                    marker_spans,
                    indent_spaces,
                    marker_pending,
                    ..
                } => {
                    if *marker_pending {
                        first.extend(marker_spans.iter().cloned());
                        *marker_pending = false;
                    } else if *indent_spaces > 0 {
                        first.push(Span::raw(" ".repeat(*indent_spaces)));
                    }
                    if *indent_spaces > 0 {
                        cont.push(Span::raw(" ".repeat(*indent_spaces)));
                    }
                }
            }
        }
        (first, cont)
    }

    fn flush_inline(&mut self) {
        if self.inline_spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.inline_spans);
        let (mut line_spans, cont_prefix) = self.take_line_prefixes();
        for span in spans {
            push_merged_span(&mut line_spans, &span.content, span.style);
        }
        let wrapped = wrap_styled_line_impl(Line::from(line_spans), self.width, &cont_prefix, true);
        self.out.extend(wrapped);
    }

    fn push_inline_text(&mut self, raw: &str, style: Style) {
        let clean = sanitize_text(raw);
        if !clean.contains('\n') {
            self.push_span(&clean, style);
            return;
        }
        let mut segments = clean.split('\n').peekable();
        while let Some(seg) = segments.next() {
            self.push_span(seg, style);
            if segments.peek().is_some() {
                if self.table.as_ref().is_some_and(|t| t.in_cell) {
                    self.push_span(" ", style);
                } else {
                    self.flush_inline();
                }
            }
        }
    }

    fn handle_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start_tag(tag),
            Event::End(tag) => self.end_tag(tag),
            Event::Text(text) => {
                if self.in_code_block {
                    self.code_buf.push_str(&text);
                } else if self.image_dest.is_some() {
                    self.image_alt.push_str(&text);
                } else {
                    let style = self.current_style();
                    self.push_inline_text(&text, style);
                }
            }
            Event::Code(code) => {
                let clean = sanitize_single_line(&code);
                if self.image_dest.is_some() {
                    self.image_alt.push_str(&clean);
                } else {
                    let style = self
                        .current_style()
                        .fg(self.theme.inline_code)
                        .remove_modifier(Modifier::UNDERLINED);
                    self.push_span(&clean, style);
                }
            }
            Event::Html(html) => {
                if self.in_code_block {
                    self.code_buf.push_str(&html);
                } else {
                    self.emit_blank_separator_if_needed();
                    let trimmed = html.strip_suffix('\n').unwrap_or(&html);
                    let clean = sanitize_text(trimmed);
                    for line in clean.split('\n') {
                        self.push_span(line, Style::default().fg(self.theme.muted));
                        self.flush_inline();
                    }
                    self.need_blank_line = true;
                }
            }
            Event::InlineHtml(html) => {
                let clean = sanitize_single_line(&html);
                if self.image_dest.is_some() {
                    self.image_alt.push_str(&clean);
                } else {
                    self.push_span(&clean, Style::default().fg(self.theme.muted));
                }
            }
            Event::SoftBreak => {
                if self.in_code_block {
                    self.code_buf.push('\n');
                } else if self.image_dest.is_some() {
                    self.image_alt.push(' ');
                } else {
                    let style = self.current_style();
                    self.push_span(" ", style);
                }
            }
            Event::HardBreak => {
                if self.in_code_block {
                    self.code_buf.push('\n');
                } else if self.image_dest.is_some() {
                    self.image_alt.push(' ');
                } else if self.table.as_ref().is_some_and(|t| t.in_cell) {
                    let style = self.current_style();
                    self.push_span(" ", style);
                } else {
                    self.flush_inline();
                    if self.inline_spans.is_empty()
                        && let Some(PrefixFrame::ListItem {
                            marker_pending: true,
                            ..
                        }) = self.prefix_stack.last()
                    {
                        let (prefix, _) = self.take_line_prefixes();
                        self.out.push(Line::from(prefix));
                    }
                }
            }
            Event::Rule => {
                self.flush_inline();
                self.emit_blank_separator_if_needed();
                let (prefix, _) = self.take_line_prefixes();
                let prefix_w: usize = prefix.iter().map(Span::width).sum();
                let avail = self.width.saturating_sub(prefix_w);
                let rule_len = if avail >= 3 { avail } else { avail.max(1) };
                let mut spans = prefix;
                spans.push(Span::styled(
                    "─".repeat(rule_len),
                    Style::default().fg(self.theme.muted),
                ));
                self.out.push(Line::from(spans));
                self.need_blank_line = true;
            }
            Event::TaskListMarker(checked) => {
                let (label, color) = if checked {
                    ("[x] ", self.theme.ok)
                } else {
                    ("[ ] ", self.theme.muted)
                };
                if let Some(PrefixFrame::ListItem {
                    is_ordered,
                    marker_spans,
                    indent_spaces,
                    marker_pending: true,
                }) = self.prefix_stack.last_mut()
                {
                    if *is_ordered {
                        marker_spans.push(Span::styled(label, Style::default().fg(color)));
                        *indent_spaces += label.width();
                    } else {
                        *marker_spans = vec![Span::styled(label, Style::default().fg(color))];
                        *indent_spaces = label.width();
                    }
                } else {
                    self.push_span(label, Style::default().fg(color));
                }
            }
            Event::FootnoteReference(name) => {
                let clean = sanitize_single_line(&name);
                self.push_span(
                    &format!("[^{clean}]"),
                    Style::default().fg(self.theme.muted),
                );
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                let clean = sanitize_single_line(&math);
                self.push_span(&clean, Style::default().fg(self.theme.accent));
            }
        }
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                self.flush_inline();
                self.emit_blank_separator_if_needed();
            }
            Tag::Heading { level, .. } => {
                self.flush_inline();
                self.emit_blank_separator_if_needed();
                self.style_stack.push(heading_style(level, self.theme));
            }
            Tag::BlockQuote(_) => {
                self.flush_inline();
                self.emit_blank_separator_if_needed();
                self.prefix_stack.push(PrefixFrame::BlockQuote);
            }
            Tag::CodeBlock(kind) => {
                self.flush_inline();
                self.emit_blank_separator_if_needed();
                self.in_code_block = true;
                self.code_buf.clear();
                self.code_lang = match kind {
                    CodeBlockKind::Fenced(info) => sanitize_single_line(&info),
                    CodeBlockKind::Indented => String::new(),
                };
            }
            Tag::List(start) => {
                self.flush_inline();
                if self.list_stack.is_empty() {
                    self.emit_blank_separator_if_needed();
                } else {
                    self.need_blank_line = false;
                }
                let depth = self.list_stack.len();
                self.list_stack.push(ListContext {
                    next_index: start,
                    depth,
                });
            }
            Tag::Item => {
                self.flush_inline();
                if self.need_blank_line {
                    self.emit_blank_separator_if_needed();
                }
                let (is_ordered, marker_spans, indent_spaces) =
                    if let Some(ctx) = self.list_stack.last_mut() {
                        if let Some(idx) = &mut ctx.next_index {
                            let label = format!("{idx}. ");
                            *idx += 1;
                            let w = label.width();
                            (
                                true,
                                vec![Span::styled(label, Style::default().fg(self.theme.accent))],
                                w,
                            )
                        } else if ctx.depth == 0 {
                            (
                                false,
                                vec![Span::styled("• ", Style::default().fg(self.theme.accent))],
                                2,
                            )
                        } else {
                            (
                                false,
                                vec![Span::styled("◦ ", Style::default().fg(self.theme.muted))],
                                2,
                            )
                        }
                    } else {
                        (
                            false,
                            vec![Span::styled("• ", Style::default().fg(self.theme.accent))],
                            2,
                        )
                    };
                self.prefix_stack.push(PrefixFrame::ListItem {
                    is_ordered,
                    marker_spans,
                    indent_spaces,
                    marker_pending: true,
                });
            }
            Tag::Table(alignments) => {
                self.flush_inline();
                self.emit_blank_separator_if_needed();
                self.table = Some(TableState {
                    alignments,
                    headers: Vec::new(),
                    rows: Vec::new(),
                    current_row: Vec::new(),
                    current_cell: Vec::new(),
                    in_head: false,
                    in_cell: false,
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = true;
                    table.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(table) = &mut self.table {
                    table.in_cell = true;
                    table.current_cell.clear();
                }
            }
            Tag::Emphasis => {
                let s = self.current_style().add_modifier(Modifier::ITALIC);
                self.style_stack.push(s);
            }
            Tag::Strong => {
                let s = self.current_style().add_modifier(Modifier::BOLD);
                self.style_stack.push(s);
            }
            Tag::Strikethrough => {
                let s = self.current_style().add_modifier(Modifier::CROSSED_OUT);
                self.style_stack.push(s);
            }
            Tag::Link { dest_url, .. } => {
                let s = self
                    .current_style()
                    .fg(self.theme.accent)
                    .add_modifier(Modifier::UNDERLINED);
                self.style_stack.push(s);
                self.link = Some(LinkState {
                    dest_url: sanitize_single_line(&dest_url),
                    spans: Vec::new(),
                    plain_text: String::new(),
                });
            }
            Tag::Image { dest_url, .. } => {
                self.image_dest = Some(sanitize_single_line(&dest_url));
                self.image_alt.clear();
            }
            Tag::FootnoteDefinition(name) => {
                self.flush_inline();
                self.emit_blank_separator_if_needed();
                let clean = sanitize_single_line(&name);
                self.push_span(
                    &format!("[^{clean}]: "),
                    Style::default().fg(self.theme.muted),
                );
            }
            Tag::HtmlBlock
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript => {}
        }
    }

    fn end_tag(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_inline();
                self.need_blank_line = true;
            }
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.pop_style();
                self.need_blank_line = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                if matches!(self.prefix_stack.last(), Some(PrefixFrame::BlockQuote)) {
                    self.prefix_stack.pop();
                }
                self.need_blank_line = true;
            }
            TagEnd::CodeBlock => {
                self.in_code_block = false;
                self.render_code_block();
                self.need_blank_line = true;
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.list_stack.pop();
                if self.list_stack.is_empty() {
                    self.need_blank_line = true;
                }
            }
            TagEnd::Item => {
                self.flush_inline();
                if let Some(PrefixFrame::ListItem {
                    marker_pending: true,
                    ..
                }) = self.prefix_stack.last()
                {
                    let (prefix, _) = self.take_line_prefixes();
                    if !prefix.is_empty() {
                        self.out.push(Line::from(prefix));
                    }
                }
                if matches!(self.prefix_stack.last(), Some(PrefixFrame::ListItem { .. })) {
                    self.prefix_stack.pop();
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.render_table(table);
                    self.need_blank_line = true;
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = false;
                    if !table.current_row.is_empty() {
                        table.headers = std::mem::take(&mut table.current_row);
                    }
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.current_row);
                    if table.in_head {
                        table.headers = row;
                    } else {
                        table.rows.push(row);
                    }
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    table.in_cell = false;
                    let cell = std::mem::take(&mut table.current_cell);
                    table.current_row.push(cell);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.pop_style();
            }
            TagEnd::Link => {
                self.pop_style();
                if let Some(link) = self.link.take() {
                    let url = link.dest_url.trim().to_owned();
                    let label = link.plain_text.trim().to_owned();
                    for span in link.spans {
                        self.push_span(&span.content, span.style);
                    }
                    if !url.is_empty() && label != url {
                        self.push_span(&format!(" ({url})"), Style::default().fg(self.theme.muted));
                    }
                }
            }
            TagEnd::Image => {
                let url = sanitize_single_line(self.image_dest.take().as_deref().unwrap_or(""));
                let alt = sanitize_single_line(&std::mem::take(&mut self.image_alt));
                let formatted = match (alt.is_empty(), url.is_empty()) {
                    (false, false) if alt != url => format!("[img: {alt} ({url})]"),
                    (false, _) => format!("[img: {alt}]"),
                    (true, false) => format!("[img: {url}]"),
                    (true, true) => "[img]".to_owned(),
                };
                self.push_span(&formatted, Style::default().fg(self.theme.muted));
            }
            TagEnd::FootnoteDefinition => {
                self.flush_inline();
                self.need_blank_line = true;
            }
            TagEnd::HtmlBlock
            | TagEnd::MetadataBlock(_)
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript => {}
        }
    }

    fn pop_style(&mut self) {
        if self.style_stack.len() > 1 {
            self.style_stack.pop();
        }
    }

    fn render_code_block(&mut self) {
        let code = std::mem::take(&mut self.code_buf);
        let lang = std::mem::take(&mut self.code_lang);
        let (first_prefix, cont_prefix) = self.take_line_prefixes();
        let prefix_w: usize = cont_prefix.iter().map(Span::width).sum();
        let avail = self.width.saturating_sub(prefix_w).max(1);
        let use_guide = avail > 2;

        let lang_label = lang.split_whitespace().next().unwrap_or("");
        let mut used_first_prefix = false;

        if use_guide || !lang_label.is_empty() {
            let prefix = if !used_first_prefix {
                used_first_prefix = true;
                first_prefix.clone()
            } else {
                cont_prefix.clone()
            };
            let mut header_spans = prefix;
            if !use_guide {
                header_spans.push(Span::styled(
                    lang_label.to_owned(),
                    Style::default()
                        .fg(self.theme.accent)
                        .add_modifier(Modifier::BOLD),
                ));
            } else if !lang_label.is_empty() {
                header_spans.push(Span::styled("╭─ ", Style::default().fg(self.theme.muted)));
                header_spans.push(Span::styled(
                    lang_label.to_owned(),
                    Style::default()
                        .fg(self.theme.accent)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                let bar = if avail >= 4 { "╭───" } else { "╭─" };
                header_spans.push(Span::styled(bar, Style::default().fg(self.theme.muted)));
            }
            let wrapped =
                wrap_styled_line_impl(Line::from(header_spans), self.width, &cont_prefix, false);
            self.out.extend(wrapped);
        }

        let highlighted = highlight_code(&lang, &code, self.theme);
        for code_line in highlighted {
            let line_prefix = if !used_first_prefix {
                used_first_prefix = true;
                first_prefix.clone()
            } else {
                cont_prefix.clone()
            };
            let mut full_prefix = line_prefix;
            let mut wrap_cont = cont_prefix.clone();
            if use_guide {
                let guide = Span::styled("│ ", Style::default().fg(self.theme.muted));
                full_prefix.push(guide.clone());
                wrap_cont.push(guide);
            }
            let mut spans = full_prefix;
            if code_line.spans.is_empty() {
                self.out.push(Line::from(spans));
            } else {
                for span in code_line.spans {
                    push_merged_span(&mut spans, &span.content, span.style);
                }
                let wrapped =
                    wrap_styled_line_impl(Line::from(spans), self.width, &wrap_cont, false);
                self.out.extend(wrapped);
            }
        }

        if use_guide {
            let mut footer_spans = if !used_first_prefix {
                first_prefix
            } else {
                cont_prefix
            };
            let footer_text = if avail >= 3 { "╰──" } else { "╰─" };
            footer_spans.push(Span::styled(
                footer_text,
                Style::default().fg(self.theme.muted),
            ));
            self.out.push(Line::from(footer_spans));
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        self.flush_inline();
        while let Some(last) = self.out.last() {
            if last.spans.is_empty() || last.spans.iter().all(|s| s.content.is_empty()) {
                self.out.pop();
            } else {
                break;
            }
        }
        self.out
    }
}

fn heading_style(level: HeadingLevel, theme: &Theme) -> Style {
    match level {
        HeadingLevel::H1 => Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        HeadingLevel::H2 => Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
        HeadingLevel::H3 => Style::default()
            .fg(theme.syntax_type)
            .add_modifier(Modifier::BOLD),
        HeadingLevel::H4 => Style::default().add_modifier(Modifier::BOLD),
        HeadingLevel::H5 | HeadingLevel::H6 => Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::BOLD),
    }
}
/// Render GFM Markdown into wrapped [`Line<'static>`] values bounded by `width`
/// display columns using `theme`.
///
/// Untrusted input is sanitized before parsing and every derived fragment is
/// re-sanitized so raw escape sequences, control characters, BiDi overrides, and
/// Unicode line/paragraph separators never enter any [`Span`].
pub(crate) fn render_markdown(input: &str, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    if input.trim().is_empty() {
        return Vec::new();
    }
    let sanitized = sanitize_text(input);
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(&sanitized, options);
    let mut renderer = Renderer::new(width, theme);
    for event in parser {
        renderer.handle_event(event);
    }
    renderer.finish()
}

mod tables;
mod wrap;

pub(crate) use wrap::wrap_styled_line;
use wrap::{push_merged_span, wrap_styled_line_impl};
