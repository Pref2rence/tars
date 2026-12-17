//! Conversation-first terminal layout; commands and sessions appear on demand.
mod panels;
mod splash;
mod surface;

#[cfg(test)]
pub(crate) use crate::app::layout::{conversation_height, transcript_width};
#[cfg(test)]
pub(crate) use crate::text::format_queue_preview;
pub(crate) use surface::{draw, draw_motion};
