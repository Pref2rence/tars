//! Tool lifecycle contract re-exported from `tars_kernel::tool` and shared result builders.

use causa::kernel::{MediaRef, ToolCallContext, ToolOutput, ToolResultPayload, ToolResultStatus};

pub use tars_kernel::tool::*;

/// Build a [`ToolResultPayload`] with JSON output for `call`.
pub fn result(
    call: &ToolCallContext,
    status: ToolResultStatus,
    content: serde_json::Value,
) -> ToolResultPayload {
    ToolResultPayload::new(call.call_block_id, status, ToolOutput::new(content))
}

/// Build a [`ToolResultPayload`] with JSON output and attached [`MediaRef`] handles for `call`.
pub fn result_with_media(
    call: &ToolCallContext,
    status: ToolResultStatus,
    content: serde_json::Value,
    media: Vec<MediaRef>,
) -> ToolResultPayload {
    ToolResultPayload::new(call.call_block_id, status, ToolOutput::new(content)).with_media(media)
}
