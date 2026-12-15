use causa::kernel::{BlockContent, BlockMeta, ContextBlock, Role};
use causa::runtime::new_block_id;
pub use tars_context::media::multimodal_input;

/// Create a fresh identified user text block without changing existing materials.
pub fn text_input(text: impl Into<String>) -> ContextBlock {
    ContextBlock::new(
        new_block_id(),
        BlockContent::text(Role::User, text),
        BlockMeta::from_source("user"),
    )
}
