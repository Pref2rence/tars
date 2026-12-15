use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui_textarea::{TextArea, WrapMode};

mod complete;
pub(crate) mod editor;
mod graphemes;
pub(crate) mod image;
mod onboarding;
pub(crate) mod paste;
pub(crate) use complete::{
    CompleteResult, CompletionContext, ModelArgCompletion, SlashCommandCandidate, char_col_to_byte,
    complete_editor, complete_slash_arg, replace_range_in_editor, set_editor_text,
    set_editor_text_and_cursor, slash_command_takes_args,
};
pub(crate) use graphemes::edit;
pub(crate) use onboarding::FolderTrustWizard;
pub(crate) use paste::PasteStore;

pub(crate) fn editor() -> TextArea<'static> {
    let mut editor = TextArea::default();
    // `Word` never breaks CJK runs (no spaces) or long words, so text grows
    // past the composer box and the caret can leave the rendered area.
    editor.set_wrap_mode(WrapMode::WordOrGlyph);
    editor.set_cursor_line_style(ratatui::style::Style::default());
    editor
}

pub(crate) fn control(key: KeyEvent, letter: char) -> bool {
    key.kind == KeyEventKind::Press
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && key.code == KeyCode::Char(letter)
}
