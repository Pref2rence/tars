use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui_textarea::{TextArea, WrapMode};

mod complete;
pub(crate) mod editor;
mod graphemes;
pub(crate) mod image;
mod onboarding;
pub(crate) mod paste;
pub(crate) use complete::{
    CompleteResult, ModelArgCompletion, SlashCommandCandidate, char_col_to_byte, complete_copy_arg,
    complete_editor, complete_effort_arg, complete_model_arg, complete_notify_arg,
    complete_thinking_arg, replace_range_in_editor, set_editor_text, slash_command_takes_args,
    strip_copy_command_prefix, strip_effort_command_prefix, strip_model_command_prefix,
    strip_notify_command_prefix, strip_thinking_command_prefix,
};
pub(crate) use graphemes::edit;
pub(crate) use onboarding::FolderTrustWizard;
pub(crate) use paste::PasteStore;

pub(crate) fn editor() -> TextArea<'static> {
    let mut editor = TextArea::default();
    editor.set_wrap_mode(WrapMode::Word);
    editor.set_cursor_line_style(ratatui::style::Style::default());
    editor
}

pub(crate) fn control(key: KeyEvent, letter: char) -> bool {
    key.kind == KeyEventKind::Press
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && key.code == KeyCode::Char(letter)
}
