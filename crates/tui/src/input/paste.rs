use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui_textarea::{CursorMove, TextArea};

/// Minimum normalized line count that collapses a paste into a chip.
pub(crate) const LARGE_PASTE_MIN_LINES: usize = 6;

/// Minimum normalized Unicode character count that collapses a paste into a chip.
pub(crate) const LARGE_PASTE_MIN_CHARS: usize = 400;

/// One collapsed large paste held in memory for lossless expansion on submit or `$EDITOR`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PastedChunk {
    pub(crate) id: usize,
    pub(crate) label: String,
    pub(crate) content: String,
    pub(crate) lines: usize,
    pub(crate) chars: usize,
}

/// Per-composer store of collapsed paste chips and monotonic chip IDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PasteStore {
    next_id: usize,
    chunks: Vec<PastedChunk>,
}

impl Default for PasteStore {
    fn default() -> Self {
        Self {
            next_id: 1,
            chunks: Vec::new(),
        }
    }
}

impl PasteStore {
    #[cfg(test)]
    pub(crate) fn chunks(&self) -> &[PastedChunk] {
        &self.chunks
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.chunks.clear();
        self.next_id = 1;
    }

    /// Normalize pasted text and either insert a collapsible chip (when reaching the
    /// line or char threshold in multiline mode) or insert inline.
    ///
    /// Returns `true` when a collapsed chip was inserted.
    pub(crate) fn paste(
        &mut self,
        editor: &mut TextArea<'static>,
        text: &str,
        multiline: bool,
    ) -> bool {
        let sanitized = sanitize_paste(text, multiline);
        let lines = if sanitized.is_empty() {
            0
        } else {
            sanitized.lines().count()
        };
        let chars = sanitized.chars().count();
        if multiline && (lines >= LARGE_PASTE_MIN_LINES || chars >= LARGE_PASTE_MIN_CHARS) {
            let id = self.next_id;
            self.next_id += 1;
            let label = if lines >= 2 {
                format!("[Pasted text #{id} +{lines} lines]")
            } else {
                format!("[Pasted text #{id} ({chars} chars)]")
            };
            self.chunks.push(PastedChunk {
                id,
                label: label.clone(),
                content: sanitized,
                lines,
                chars,
            });
            editor.insert_str(label);
            true
        } else {
            editor.insert_str(sanitized);
            false
        }
    }

    /// Handle an editor key press, removing an entire chip label atomically when
    /// `Backspace` or `Delete` targets a chip span, and pruning unreferenced chunks.
    pub(crate) fn edit(&mut self, editor: &mut TextArea<'static>, key: KeyEvent) {
        if self.chunks.is_empty() {
            super::edit(editor, key);
            return;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let is_backspace = key.code == KeyCode::Backspace;
        let is_delete = key.code == KeyCode::Delete;
        if plain
            && (is_backspace || is_delete)
            && !editor.is_selecting()
            && let Some(span) = find_targeted_chip_span(editor, &self.chunks, is_backspace)
        {
            remove_byte_span_on_cursor_line(editor, span.0, span.1);
            self.prune(editor.lines());
            return;
        }
        super::edit(editor, key);
        self.prune(editor.lines());
    }

    /// Retain only chunks whose chip label still appears verbatim in `lines`.
    pub(crate) fn prune(&mut self, lines: &[String]) {
        self.chunks
            .retain(|chunk| lines.iter().any(|line| line.contains(&chunk.label)));
    }

    /// Single-pass lossless expansion of chip labels back into original pasted content.
    ///
    /// Because scanning jumps past each replaced label without re-scanning inserted
    /// content, pasted text containing `[Pasted text #...]` is never double-expanded.
    pub(crate) fn expand(&self, text: &str) -> String {
        if self.chunks.is_empty() || text.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        while pos < text.len() {
            let mut next_match: Option<(usize, &PastedChunk)> = None;
            for chunk in &self.chunks {
                if let Some(rel) = text[pos..].find(&chunk.label) {
                    let abs = pos + rel;
                    if next_match.is_none_or(|(best, _)| abs < best) {
                        next_match = Some((abs, chunk));
                    }
                }
            }
            let Some((match_idx, chunk)) = next_match else {
                out.push_str(&text[pos..]);
                break;
            };
            out.push_str(&text[pos..match_idx]);
            out.push_str(&chunk.content);
            pos = match_idx + chunk.label.len();
        }
        out
    }
}

pub(crate) fn sanitize_paste(text: &str, multiline: bool) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .chars()
        .filter(|c| !c.is_control() || (multiline && matches!(c, '\n' | '\t')))
        .collect()
}

fn find_targeted_chip_span(
    editor: &TextArea<'static>,
    chunks: &[PastedChunk],
    is_backspace: bool,
) -> Option<(usize, usize)> {
    let cursor = editor.cursor();
    let row = cursor.0;
    let char_col = cursor.1;
    let line = editor.lines().get(row)?;
    if !chunks.iter().any(|chunk| line.contains(&chunk.label)) {
        return None;
    }
    let cursor_byte = super::char_col_to_byte(line, char_col);
    for chunk in chunks {
        for (start_byte, _) in line.match_indices(&chunk.label) {
            let end_byte = start_byte + chunk.label.len();
            let hit = if is_backspace {
                start_byte < cursor_byte && cursor_byte <= end_byte
            } else {
                start_byte <= cursor_byte && cursor_byte < end_byte
            };
            if hit {
                return Some((start_byte, end_byte));
            }
        }
    }
    None
}

fn remove_byte_span_on_cursor_line(
    editor: &mut TextArea<'static>,
    start_byte: usize,
    end_byte: usize,
) {
    let row = editor.cursor().0;
    let Some(line) = editor.lines().get(row) else {
        return;
    };
    if start_byte >= end_byte
        || end_byte > line.len()
        || !line.is_char_boundary(start_byte)
        || !line.is_char_boundary(end_byte)
    {
        return;
    }
    let start_col = line[..start_byte].chars().count();
    let end_col = line[..end_byte].chars().count();
    move_col(editor, end_col);
    editor.start_selection();
    move_col(editor, start_col);
    editor.delete_char();
    editor.cancel_selection();
}

fn move_col(editor: &mut TextArea<'static>, column: usize) {
    while editor.cursor().1 > column {
        editor.move_cursor(CursorMove::Back);
    }
    while editor.cursor().1 < column {
        editor.move_cursor(CursorMove::Forward);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn small_paste_stays_inline_and_large_pastes_collapse_with_correct_labels() {
        let mut editor = crate::input::editor();
        let mut store = PasteStore::default();

        // 5 lines, short -> inline
        assert!(!store.paste(&mut editor, "1\n2\n3\n4\n5", true));
        assert!(store.is_empty());
        assert_eq!(editor.lines().len(), 5);

        // 6 lines -> collapsed chip
        editor = crate::input::editor();
        let six_lines = "a\r\nb\nc\rd\ne\nf";
        assert!(store.paste(&mut editor, six_lines, true));
        assert_eq!(editor.lines(), &["[Pasted text #1 +6 lines]"]);
        assert_eq!(store.chunks().len(), 1);
        assert_eq!(store.chunks()[0].lines, 6);
        assert_eq!(store.chunks()[0].content, "a\nb\nc\nd\ne\nf");

        // 10 lines with trailing `\n` (pbpaste / wc -l convention) -> +10 lines, not +11 lines
        let mut trailing_nl_editor = crate::input::editor();
        let mut trailing_nl_store = PasteStore::default();
        let ten_with_trailing_nl = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        assert!(trailing_nl_store.paste(&mut trailing_nl_editor, ten_with_trailing_nl, true));
        assert_eq!(trailing_nl_editor.lines(), &["[Pasted text #1 +10 lines]"]);
        assert_eq!(trailing_nl_store.chunks()[0].lines, 10);
        assert_eq!(
            trailing_nl_store.expand(&trailing_nl_editor.lines().join("\n")),
            ten_with_trailing_nl
        );

        // Single-line 400 chars -> collapsed chip with char count
        editor = crate::input::editor();
        let long_line = "x".repeat(400);
        assert!(store.paste(&mut editor, &long_line, true));
        assert_eq!(editor.lines(), &["[Pasted text #2 (400 chars)]"]);
        assert_eq!(store.chunks().len(), 2);
        assert_eq!(store.chunks()[1].chars, 400);
    }

    #[test]
    fn utf8_prefix_before_chip_atomic_backspace_and_delete_never_panics() {
        let mut editor = crate::input::editor();
        let mut store = PasteStore::default();

        editor.insert_str("中文前缀🚀 ");
        let body = "l1\nl2\nl3\nl4\nl5\nl6";
        assert!(store.paste(&mut editor, body, true));
        editor.insert_str(" 后缀");

        // Move left past " 后缀" (3 chars) to sit immediately after the chip.
        for _ in 0..3 {
            store.edit(&mut editor, key(KeyCode::Left));
        }
        store.edit(&mut editor, key(KeyCode::Backspace));
        assert_eq!(editor.lines(), &["中文前缀🚀  后缀"]);
        assert!(store.is_empty());

        // Now test Delete from immediately before the chip.
        editor = crate::input::editor();
        editor.insert_str("你好 ");
        assert!(store.paste(&mut editor, body, true));
        editor.insert_str(" end");
        let target_col = "你好 ".chars().count();
        move_col(&mut editor, target_col);
        store.edit(&mut editor, key(KeyCode::Delete));
        assert_eq!(editor.lines(), &["你好  end"]);
        assert!(store.is_empty());
    }

    #[test]
    fn expand_is_single_pass_and_never_double_expands_literal_chip_text() {
        let mut editor = crate::input::editor();
        let mut store = PasteStore::default();

        let payload1 = format!(
            "first line\n[Pasted text #2 +6 lines]\n3\n4\n5\n{}",
            "z".repeat(10)
        );
        let payload2 = "second\n2\n3\n4\n5\n6";
        assert!(store.paste(&mut editor, &payload1, true));
        editor.insert_str(" && ");
        assert!(store.paste(&mut editor, payload2, true));

        let raw = editor.lines().join("\n");
        let expanded = store.expand(&raw);
        assert_eq!(expanded, format!("{payload1} && {payload2}"));
    }
}
