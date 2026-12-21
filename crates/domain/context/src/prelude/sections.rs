//! Pure XML section rendering, canonicalization, and prelude block construction helpers.

use super::budget::{RenderedSections, push_xml_escaped};
use super::contract::{
    BASE_HOST_CONTRACT, DynamicSection, PRELUDE_BASE_SOURCE, PRELUDE_STATIC_CUSTOM_SOURCE,
};
use super::types::{CapabilityCategory, PreludeDefinition, PreludeRuntimeState};
use causa::kernel::{BlockContent, BlockId, BlockMeta, ContentPart, ContextBlock, Role};
use tars_kernel::policy::escape_untrusted_text;

pub(super) fn section_index(sec: DynamicSection) -> usize {
    match sec {
        DynamicSection::UserInstructions => 0,
        DynamicSection::WorkspaceInstructions => 1,
        DynamicSection::Skills => 2,
        DynamicSection::Agents => 3,
        DynamicSection::Env => 4,
        DynamicSection::DynamicCustom => 5,
    }
}

pub(super) fn build_static_blocks(definition: &PreludeDefinition) -> Vec<ContextBlock> {
    if definition.system_prompt_mode == tars_kernel::definition::SystemPromptMode::ReplaceAll
        && let Some(custom) = &definition.static_custom
        && !custom.is_empty()
    {
        return vec![make_block(
            Role::System,
            PRELUDE_STATIC_CUSTOM_SOURCE,
            custom.0.clone(),
        )];
    }
    let mut blocks = vec![make_block(
        Role::System,
        PRELUDE_BASE_SOURCE,
        BASE_HOST_CONTRACT.to_owned(),
    )];
    if let Some(custom) = &definition.static_custom
        && !custom.is_empty()
    {
        blocks.push(make_block(
            Role::System,
            PRELUDE_STATIC_CUSTOM_SOURCE,
            custom.0.clone(),
        ));
    }
    blocks
}

pub(super) fn leading_static_blocks(
    existing_blocks: &[ContextBlock],
    definition: &PreludeDefinition,
) -> (Vec<ContextBlock>, usize) {
    let mut static_blocks = Vec::new();
    for block in existing_blocks {
        let is_sys = matches!(
            block.content(),
            BlockContent::Message {
                role: Role::System,
                ..
            }
        );
        if is_sys {
            static_blocks.push(block.clone());
        } else if !matches!(block.content(), BlockContent::ToolChange(_)) {
            break;
        }
    }
    if static_blocks.is_empty() {
        static_blocks = build_static_blocks(definition);
    }
    let bytes = blocks_text_bytes(&static_blocks);
    (static_blocks, bytes)
}

pub(super) fn blocks_text_bytes(blocks: &[ContextBlock]) -> usize {
    blocks
        .iter()
        .filter_map(extract_text)
        .map(|s| s.len())
        .sum()
}

pub(super) fn sanitize_instruction_text(raw: &str, outer_tag: &str) -> String {
    let escaped = escape_untrusted_text(raw);
    let closing = format!("</{outer_tag}");
    neutralize_case_insensitive_closing_tag(&escaped, &closing)
}

fn neutralize_case_insensitive_closing_tag(input: &str, needle_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if !lower.contains(needle_lower) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len() + 8);
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(needle_lower) {
        let abs = pos + rel;
        // `abs` is safe on UTF-8 boundary because `needle_lower` is ASCII,
        // wait: `.to_ascii_lowercase()` preserves byte length!
        out.push_str(&input[pos..abs]);
        out.push_str("&lt;");
        out.push_str(&input[abs + 1..abs + needle_lower.len()]);
        pos = abs + needle_lower.len();
    }
    out.push_str(&input[pos..]);
    out
}

pub(super) fn render_env_body(state: &PreludeRuntimeState, skills_active: bool) -> String {
    let mut caps = state.capabilities.clone();
    if skills_active {
        caps.insert(CapabilityCategory::Skills);
    } else {
        caps.remove(&CapabilityCategory::Skills);
    }
    let caps_text = if caps.is_empty() {
        "(none)".to_owned()
    } else {
        caps.iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut ws_escaped = String::new();
    match &state.workspace_root {
        Some(root) => push_xml_escaped(&mut ws_escaped, &root.to_string_lossy()),
        None => ws_escaped.push_str("(none)"),
    }
    let mut platform_escaped = String::new();
    push_xml_escaped(&mut platform_escaped, &state.platform);
    format!(
        "platform: {platform_escaped}\nworkspace_root: {ws_escaped}\npermission_mode: {}\ncapabilities: {caps_text}",
        state.permission_mode.as_str()
    )
}

pub(super) fn rendered_section_text(
    rendered: &RenderedSections,
    sec: DynamicSection,
) -> Option<String> {
    match sec {
        DynamicSection::UserInstructions => rendered.user_instructions.clone(),
        DynamicSection::WorkspaceInstructions => rendered.workspace_instructions.clone(),
        DynamicSection::Skills => rendered.skills.clone(),
        DynamicSection::Agents => rendered.agents.clone(),
        DynamicSection::Env => rendered.env.clone(),
        DynamicSection::DynamicCustom => rendered.dynamic_custom.clone(),
    }
}

pub(super) fn removal_marker(sec: DynamicSection) -> String {
    format!("<{} removed=\"true\" />", sec.xml_tag())
}

pub(super) fn mark_updated_tag(sec: DynamicSection, canonical_xml: &str) -> String {
    let open_prefix = format!("<{}", sec.xml_tag());
    if let Some(rest) = canonical_xml.strip_prefix(&open_prefix) {
        format!("{open_prefix} updated=\"true\"{rest}")
    } else {
        canonical_xml.to_owned()
    }
}

pub(super) fn canonicalize_section_block_text(sec: DynamicSection, text: &str) -> Option<String> {
    if text == removal_marker(sec) {
        return None;
    }
    let updated_with_space = format!("<{} updated=\"true\" ", sec.xml_tag());
    let updated_with_close = format!("<{} updated=\"true\">", sec.xml_tag());
    if let Some(rest) = text.strip_prefix(&updated_with_space) {
        Some(format!("<{} {rest}", sec.xml_tag()))
    } else if let Some(rest) = text.strip_prefix(&updated_with_close) {
        Some(format!("<{}>{rest}", sec.xml_tag()))
    } else {
        Some(text.to_owned())
    }
}

pub(super) fn strip_outer_tag(sec: DynamicSection, canonical_xml: &str) -> Option<String> {
    let open = format!("<{}>\n", sec.xml_tag());
    let close = format!("\n</{}>", sec.xml_tag());
    canonical_xml
        .strip_prefix(&open)
        .and_then(|s| s.strip_suffix(&close))
        .map(str::to_owned)
}

pub(super) fn extract_text(block: &ContextBlock) -> Option<String> {
    let BlockContent::Message { parts, .. } = block.content() else {
        return None;
    };
    let mut out = String::new();
    for part in parts {
        if let ContentPart::Text(text) = part {
            out.push_str(&text.0);
        }
    }
    Some(out)
}

pub(super) fn make_block(role: Role, source: &str, text: String) -> ContextBlock {
    ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::text(role, text),
        BlockMeta::from_source(source),
    )
}
