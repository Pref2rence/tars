//! Conversation-first terminal layout; commands and sessions appear on demand.
mod panels;
mod splash;
mod surface;

#[cfg(test)]
pub(crate) use crate::app::layout::{
    activity_bar_height, conversation_height, footer_base_height, header_height,
    highlight_line_matches, scroll_bar_height, transcript_width, truncate_spans_display_width,
};
#[cfg(test)]
pub(crate) use crate::text::{
    format_queue_preview, format_workspace_label, format_workspace_label_with_home,
};
pub(crate) use surface::draw;
#[cfg(test)]
pub(crate) use surface::format_attachment_bar;
