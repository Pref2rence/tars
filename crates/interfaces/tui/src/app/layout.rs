mod cards;
mod metrics;
mod selection;

pub(crate) use cards::{
    approval_agent_prefix, approval_hint_text, build_clarification_layout, file_write_diff_lines,
    truncate_spans_display_width,
};
pub(crate) use metrics::{
    FOOTER_STACK_BELOW, content_notice_lines_and_height, conversation_height, footer_base_rows,
    format_queued_prompt_preview, has_inline_confirm, header_height, inset, layout_heights,
    transcript_width,
};
#[cfg(test)]
pub(crate) use metrics::{activity_bar_height, footer_base_height, scroll_bar_height};
pub(crate) use selection::{
    ConversationSlices, extract_selected_conversation_text, highlight_line_matches,
    highlight_line_selection,
};
