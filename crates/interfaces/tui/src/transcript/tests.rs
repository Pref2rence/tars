use super::{
    MAX_THINKING_ROWS, RowHit, Rows, ThinkingKind, ThinkingSegment, ThinkingState, Transcript,
    TranscriptSegment,
};
use causa::kernel::{BlockContent, ContentPart, Context, ContextBlock, Role};
use std::sync::Arc;

#[test]
fn untrusted_text_escapes_controls_bidi_and_separators_but_keeps_unicode() {
    let raw = "中文 😀\nline\u{202e}\u{2066}\u{2028}\ttabbed";
    let context = Context::from_blocks(vec![ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::Assistant, raw),
        Default::default(),
    )])
    .unwrap();
    let transcript = Transcript::from_materials(&context, &[]);
    assert!(transcript.text.contains("中文 😀"));
    assert!(transcript.text.contains('\n'));
    assert!(transcript.text.contains("\\u{202e}"));
    assert!(transcript.text.contains("\\u{2066}"));
    assert!(transcript.text.contains("\\u{2028}"));
    assert!(!transcript.text.contains('\u{202e}'));
    assert!(!transcript.text.contains('\u{2066}'));
    assert!(!transcript.text.contains('\u{2028}'));
    assert!(transcript.text.contains("    tabbed"));
}

#[test]
fn tool_change_without_following_brief_is_not_part_of_history_run() {
    use causa::kernel::{BlockMeta, ContentPart, TextPayload, ToolChange, ToolDefinition};
    use tars_context::compact::{HistoryRecordEntry, HistoryTrigger, RewriteKind};

    let brief = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![ContentPart::Text(TextPayload::new("brief text"))],
        },
        BlockMeta::from_source(tars_context::compact::SUMMARY_SOURCE),
    );

    let uninserted_tool_change = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolChange(ToolChange::between(
            &[],
            &[ToolDefinition::new(
                "custom_tool",
                "description",
                serde_json::json!({}),
            )],
        )),
        Default::default(),
    );

    let stripped_reply = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![ContentPart::Text(TextPayload::new("stripped reply text"))],
        },
        Default::default(),
    );

    let user_block = ContextBlock::text(
        causa::runtime::new_block_id(),
        Role::User,
        "tail user message",
    );

    let entry = HistoryRecordEntry {
        record_id: "0190a000-0000-7000-8000-000000000001".into(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Auto,
        kind: RewriteKind::Summarize,
        removed_block_count: 2,
        inserted_block_ids: vec![brief.id(), stripped_reply.id()],
    };

    // Case 1: [brief, uninserted_tool_change, stripped_reply, user_block]
    // The uninserted ToolChange has NO brief following it in the run.
    // Rule: the run must end before it! So history_range is 0..1 (brief only).
    let context1 = Context::from_blocks(vec![
        brief.clone(),
        uninserted_tool_change.clone(),
        stripped_reply.clone(),
        user_block.clone(),
    ])
    .unwrap();
    let transcript1 = Transcript::from_materials(&context1, std::slice::from_ref(&entry));
    assert_eq!(transcript1.history_range, 0..1);
    assert!(transcript1.text.contains("stripped reply text"));
    assert!(transcript1.text.contains("tail user message"));

    // Case 2: [uninserted_tool_change, brief, stripped_reply, user_block]
    // The uninserted ToolChange DOES have a brief following it in the run.
    // Rule: it is part of the run! So history_range is 0..3.
    let context2 = Context::from_blocks(vec![
        uninserted_tool_change,
        brief,
        stripped_reply,
        user_block,
    ])
    .unwrap();
    let transcript2 = Transcript::from_materials(&context2, &[entry]);
    assert_eq!(transcript2.history_range, 0..3);
    assert!(!transcript2.text.contains("stripped reply text"));
    assert!(transcript2.text.contains("tail user message"));
}

#[test]
fn from_materials_folds_prelude_prefix_updates_and_preserved_skills() {
    use causa::kernel::{BlockMeta, ToolChange, ToolDefinition};
    use tars_context::prelude::{
        PRELUDE_BASE_SOURCE, PRELUDE_ENV_SOURCE, PRELUDE_STATIC_CUSTOM_SOURCE,
        PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE,
    };

    let base = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::System, "BASE_CONTRACT_HIDDEN"),
        BlockMeta::from_source(PRELUDE_BASE_SOURCE),
    );
    let static_custom = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::System, "STATIC_CUSTOM_HIDDEN"),
        BlockMeta::from_source(PRELUDE_STATIC_CUSTOM_SOURCE),
    );
    let ws_inst = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<workspace_instructions>\nAGENTS_SECRET_LINE\n</workspace_instructions>",
        ),
        BlockMeta::from_source(PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE),
    );
    let tool_change = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolChange(ToolChange::between(
            &[],
            &[ToolDefinition::new(
                "read_file",
                "read",
                serde_json::json!({}),
            )],
        )),
        Default::default(),
    );
    let env = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "<env>\nENV_BODY_HIDDEN\n</env>"),
        BlockMeta::from_source(PRELUDE_ENV_SOURCE),
    );
    let user_msg = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "hello model"),
        BlockMeta::from_source("user"),
    );
    let env_update = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<env updated=\"true\">\nENV_UPDATED_HIDDEN\n</env>",
        ),
        BlockMeta::from_source("tars:prelude:update:env"),
    );
    let preserved_skill = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<skill_content name=\"my-skill\" sha256=\"deadbeef\">\nSKILL_BODY_HIDDEN\n</skill_content>",
        ),
        BlockMeta::from_source(tars_catalog::skills::SKILL_SOURCE),
    );
    let assistant_msg = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::Assistant, "visible assistant reply"),
        BlockMeta::from_source("assistant"),
    );

    let context = Context::from_blocks(vec![
        base,
        static_custom,
        ws_inst,
        tool_change,
        env,
        user_msg,
        env_update,
        preserved_skill,
        assistant_msg,
    ])
    .unwrap();

    let transcript = Transcript::from_materials(&context, &[]);
    assert!(
        transcript.text.contains("● Loaded instructions: AGENTS.md"),
        "{}",
        transcript.text
    );
    assert!(
        transcript
            .text
            .contains("● Instructions updated: environment"),
        "{}",
        transcript.text
    );
    assert!(
        transcript.text.contains("● Skill loaded: my-skill"),
        "{}",
        transcript.text
    );
    assert!(transcript.text.contains("❯ You\nhello model"));
    assert!(transcript.text.contains("visible assistant reply"));

    for hidden in [
        "BASE_CONTRACT_HIDDEN",
        "STATIC_CUSTOM_HIDDEN",
        "AGENTS_SECRET_LINE",
        "ENV_BODY_HIDDEN",
        "ENV_UPDATED_HIDDEN",
        "SKILL_BODY_HIDDEN",
    ] {
        assert!(
            !transcript.text.contains(hidden),
            "unexpectedly leaked {hidden}: {}",
            transcript.text
        );
    }
}

#[test]
fn from_materials_keeps_non_prelude_system_blocks_verbatim() {
    use causa::kernel::BlockMeta;

    let plain_sys = ContextBlock::text(
        causa::runtime::new_block_id(),
        Role::System,
        "CUSTOM_SYSTEM_PROMPT",
    );
    let labeled_sys = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::System, "LABELED_SYSTEM_PROMPT"),
        BlockMeta::from_source("system"),
    );
    let user = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "user prompt"),
        BlockMeta::from_source("user"),
    );

    let context = Context::from_blocks(vec![plain_sys, labeled_sys, user]).unwrap();
    let transcript = Transcript::from_materials(&context, &[]);
    assert!(transcript.text.contains("CUSTOM_SYSTEM_PROMPT"));
    assert!(transcript.text.contains("LABELED_SYSTEM_PROMPT"));
    assert!(!transcript.text.contains("Session prelude"));
}

#[test]
fn from_history_blocks_keeps_prelude_updates_and_skills_expanded() {
    use causa::kernel::BlockMeta;
    use tars_context::prelude::PRELUDE_BASE_SOURCE;

    let base = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::System, "HISTORY_BASE_BODY"),
        BlockMeta::from_source(PRELUDE_BASE_SOURCE),
    );
    let update = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<workspace_instructions updated=\"true\">\nHISTORY_UPDATE_BODY\n</workspace_instructions>",
        ),
        BlockMeta::from_source("tars:prelude:update:workspace-instructions"),
    );
    let skill = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<skill_content name=\"hist-skill\" sha256=\"abc\">\nHISTORY_SKILL_BODY\n</skill_content>",
        ),
        BlockMeta::from_source(tars_catalog::skills::SKILL_SOURCE),
    );

    let transcript = Transcript::from_history_blocks(&[base, update, skill]);
    assert!(
        transcript
            .text
            .contains("● Host instructions (host contract)"),
        "{}",
        transcript.text
    );
    assert!(transcript.text.contains("HISTORY_BASE_BODY"));
    assert!(
        transcript
            .text
            .contains("● Updated instructions (AGENTS.md)"),
        "{}",
        transcript.text
    );
    assert!(transcript.text.contains("HISTORY_UPDATE_BODY"));
    assert!(
        transcript.text.contains("● Skill (hist-skill)"),
        "{}",
        transcript.text
    );
    assert!(transcript.text.contains("HISTORY_SKILL_BODY"));
    assert!(!transcript.text.contains("· folded"));
}

#[test]
fn from_materials_compacts_task_notification_and_escapes_controls() {
    use causa::kernel::BlockMeta;

    let long_body = "x".repeat(300);
    let xml = format!(
        "<task-notification source=\"agent_operation\" id=\"7\" operation_id=\"op-12345\" agent_id=\"agent-2\" agent_name=\"bad\u{202e}\x1b[31magent\" status=\"completed\" priority=\"normal\">\n<summary>Finished\u{202e}\x1b[0m scan: {long_body}</summary>\n</task-notification>"
    );
    let block = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, &xml),
        BlockMeta::from_source(tars_execution::events::TASK_NOTIFICATION_SOURCE),
    );
    let context = Context::from_blocks(vec![block]).unwrap();
    let compact = Transcript::from_materials(&context, &[]);

    assert!(
        compact
            .text
            .contains("● Task notification · bad\\u{202e}\\x1b[31magent (completed) · op op-12345"),
        "{}",
        compact.text
    );
    assert!(
        compact.text.contains("Finished\\u{202e}\\x1b[0m scan:"),
        "{}",
        compact.text
    );
    assert!(compact.text.contains('…'), "{}", compact.text);
    assert!(
        !compact.text.contains("<task-notification"),
        "raw XML envelope must be compacted: {}",
        compact.text
    );
    assert!(!compact.text.contains('\x1b'));
    assert!(!compact.text.contains('\u{202e}'));
}

#[test]
fn from_history_blocks_keeps_task_notification_expanded() {
    use causa::kernel::BlockMeta;

    let xml = "<task-notification source=\"agent_operation\" id=\"9\" operation_id=\"op-9\" agent_id=\"a1\" agent_name=\"explore\" status=\"completed\" priority=\"normal\">\nfull archived body\n</task-notification>";
    let block = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, xml),
        BlockMeta::from_source(tars_execution::events::TASK_NOTIFICATION_SOURCE),
    );
    let expanded = Transcript::from_history_blocks(&[block]);
    assert!(
        expanded
            .text
            .contains("● Task notification · tars:task-notification"),
        "{}",
        expanded.text
    );
    assert!(
        expanded.text.contains("full archived body"),
        "{}",
        expanded.text
    );
    assert!(
        expanded.text.contains("<task-notification"),
        "{}",
        expanded.text
    );
}

#[test]
fn from_materials_compacts_malformed_task_notification_and_multiline_attrs() {
    use causa::kernel::BlockMeta;

    let malformed = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "plain fallback\nbody\x1b[31m"),
        BlockMeta::from_source(tars_execution::events::TASK_NOTIFICATION_SOURCE),
    );
    let multiline_attr = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<task-notification agent_name=\"alpha\nbeta\" status=\"done\nnow\" operation_id=\"op\n1\">\n<summary>ok</summary>\n</task-notification>",
        ),
        BlockMeta::from_source(tars_execution::events::TASK_NOTIFICATION_SOURCE),
    );
    let context = Context::from_blocks(vec![malformed, multiline_attr]).unwrap();
    let transcript = Transcript::from_materials(&context, &[]);

    assert!(
        transcript
            .text
            .contains("● Task notification\n  plain fallback body\\x1b[31m"),
        "{}",
        transcript.text
    );
    assert!(
        transcript
            .text
            .contains("● Task notification · alpha beta (done now) · op op 1\n  ok"),
        "{}",
        transcript.text
    );
}

#[test]
fn from_materials_truncates_multibyte_utf8_task_notification_safely() {
    use causa::kernel::BlockMeta;

    let utf8_op = "操作-".repeat(12);
    let utf8_body = "中文测试内容🎉".repeat(30);
    let xml = format!(
        "<task-notification agent_name=\"测试代理\" status=\"completed\" operation_id=\"{utf8_op}\">\n{utf8_body}\n</task-notification>"
    );
    let block = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, &xml),
        BlockMeta::from_source(tars_execution::events::TASK_NOTIFICATION_SOURCE),
    );
    let context = Context::from_blocks(vec![block]).unwrap();
    let transcript = Transcript::from_materials(&context, &[]);

    assert!(
        transcript
            .text
            .contains("● Task notification · 测试代理 (completed) · op "),
        "{}",
        transcript.text
    );
    assert!(transcript.text.contains('…'), "{}", transcript.text);
}

#[test]
fn user_turn_block_fills_the_content_width_at_80_100_120_columns() {
    use super::Rows;
    use crate::theme::Theme;
    use causa::kernel::BlockMeta;
    use ratatui::{Terminal, backend::TestBackend, widgets::Paragraph};
    use std::sync::Arc;

    let user = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "hello TARS\nsecond line"),
        BlockMeta::from_source("user"),
    );
    let context = Context::from_blocks(vec![user]).unwrap();
    let transcript = Arc::new(Transcript::from_materials(&context, &[]));
    let theme = Theme::dark();

    for width in [80u16, 100, 120] {
        let rows = Rows::wrap(transcript.clone(), width, &theme);
        assert!(
            !rows
                .lines
                .iter()
                .any(|l| l.spans.iter().any(|s| s.content == "❯ You")),
            "{width}-column block must not render a user header"
        );
        for line in &rows.lines {
            assert!(
                line.width() <= usize::from(width),
                "{width}-column row overflowed: {line:?}"
            );
        }

        let height = u16::try_from(rows.lines.len()).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new(rows.lines.clone()), frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        for row in [0usize, 1] {
            for x in 0..usize::from(width) {
                assert_eq!(
                    buffer.content()[row * usize::from(width) + x].bg,
                    theme.surface,
                    "{width}-column row {row} cell {x} is not filled"
                );
            }
        }
    }
}

#[test]
fn md05_segmented_isolation_parses_only_assistant_and_expanded_summary_bodies() {
    use super::{Rows, TranscriptSegment};
    use crate::theme::Theme;
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use ratatui::style::{Color, Modifier};
    use std::sync::Arc;
    let dark = Theme::dark();

    let md_payload =
        "# Heading\n\n**bold**\n\n```rust\nlet x = 1;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |";
    let sys = ContextBlock::text(
        causa::runtime::new_block_id(),
        Role::System,
        "# System Heading\n**sys_bold**",
    );
    let user = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, md_payload),
        BlockMeta::from_source("user"),
    );
    let call_id = causa::runtime::new_block_id();
    let tool_call = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "write_file",
            serde_json::json!({"path": "a.rs"}),
        )),
        Default::default(),
    );
    let tool_res = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "note": "# NotHeading **not_bold**"
            })),
        )),
        Default::default(),
    );
    let assistant = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::Assistant, md_payload),
        BlockMeta::from_source("assistant"),
    );

    let context = Context::from_blocks(vec![sys, user, tool_call, tool_res, assistant]).unwrap();
    let transcript = Arc::new(Transcript::from_materials(&context, &[]));

    // Only the assistant block produced MarkdownBody; everything else is PlainBody/headers.
    let md_count = transcript
        .segments
        .iter()
        .filter(|s| matches!(s, TranscriptSegment::MarkdownBody(_)))
        .count();
    assert_eq!(md_count, 1, "{:?}", transcript.segments);
    assert!(
        transcript
            .segments
            .contains(&TranscriptSegment::UserTurn(md_payload.to_owned()))
    );
    assert!(
        !transcript
            .segments
            .iter()
            .any(|s| matches!(s, TranscriptSegment::PlainBody(body) if body == md_payload))
    );

    let rows = Rows::wrap(transcript, 80, &crate::theme::Theme::dark());
    let all_row_text: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
    // User/System/Tool lines must retain literal `#`, `**`, and ```` ```rust ```` with default style.
    let sys_line_idx = all_row_text
        .iter()
        .position(|l| l == "# System Heading")
        .expect("system heading kept verbatim");
    assert!(
        rows.line(sys_line_idx)
            .unwrap()
            .spans
            .iter()
            .all(|s| s.style == ratatui::style::Style::default())
    );

    let user_heading_idx = all_row_text
        .iter()
        .position(|l| l.trim_end() == " › # Heading")
        .expect("user # Heading kept verbatim inside the turn block");
    let user_heading = rows.line(user_heading_idx).unwrap();
    assert!(
        user_heading
            .spans
            .iter()
            .all(|s| !s.style.add_modifier.contains(Modifier::BOLD)),
        "user # Heading must not be parsed as Markdown"
    );
    assert!(
        user_heading
            .spans
            .iter()
            .any(|s| s.style.bg == Some(dark.surface))
    );
    let user_bold_idx = all_row_text
        .iter()
        .position(|l| l.trim_end() == "   **bold**")
        .expect("user **bold** kept verbatim");
    assert!(
        rows.line(user_bold_idx)
            .unwrap()
            .spans
            .iter()
            .all(|s| !s.style.add_modifier.contains(Modifier::BOLD))
    );
    assert!(all_row_text.iter().any(|l| l.trim_end() == "   ```rust"));
    assert!(all_row_text.iter().any(|l| l.trim_end() == "   | A | B |"));

    // The user turn is a filled surface block with an accent gutter; neither the
    // user turn nor the assistant body renders a standalone marker row.
    let user_gutter = rows
        .lines
        .iter()
        .find(|l| l.spans.iter().any(|s| s.content == "› "))
        .unwrap();
    assert!(
        user_gutter
            .spans
            .iter()
            .any(|s| s.style.fg == Some(dark.accent))
    );
    assert!(
        user_gutter
            .spans
            .iter()
            .any(|s| s.style.bg == Some(dark.surface))
    );
    assert!(
        !rows
            .lines
            .iter()
            .any(|l| l.spans.iter().any(|s| s.content == "❯ You"))
    );
    assert!(
        !rows
            .lines
            .iter()
            .any(|l| l.spans.iter().any(|s| s.content == "● assistant"))
    );

    // Assistant Markdown heading/bold/code/table are rendered with rich styles.
    let asst_heading = rows
        .lines
        .iter()
        .find(|l| {
            l.spans.iter().any(|s| {
                s.content.contains("Heading")
                    && s.style.fg == Some(dark.accent)
                    && s.style
                        .add_modifier
                        .contains(Modifier::BOLD | Modifier::UNDERLINED)
            })
        })
        .expect("assistant heading styled");
    assert!(!asst_heading.spans.iter().any(|s| s.content.contains('#')));

    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "bold" && s.style.add_modifier.contains(Modifier::BOLD))
    }));
    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "let" && s.style.fg == Some(Color::Magenta))
    }));
    assert!(all_row_text.iter().any(|l| l.contains('┌')));
}

#[test]
fn md05_assistant_mixed_text_and_media_preserves_media_reference_cleanly() {
    use super::{Rows, TranscriptSegment};
    use causa::kernel::{BlockMeta, ContentPart, MediaRef, TextPayload};
    use ratatui::style::Modifier;
    use std::sync::Arc;

    let assistant = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![
                ContentPart::Text(TextPayload::new("# Chart\n\nSee image:")),
                ContentPart::Media(MediaRef::new("image/png", "img-1")),
                ContentPart::Text(TextPayload::new("And **summary**.")),
            ],
        },
        BlockMeta::from_source("assistant"),
    );
    let context = Context::from_blocks(vec![assistant]).unwrap();
    let transcript = Arc::new(Transcript::from_materials(&context, &[]));
    assert!(transcript.text.contains("[media image/png (img-1)]"));
    assert_eq!(
        transcript.segments,
        vec![
            TranscriptSegment::AssistantHeader,
            TranscriptSegment::MarkdownBody("# Chart\n\nSee image:".into()),
            TranscriptSegment::PlainBody("[media image/png (img-1)]".into()),
            TranscriptSegment::MarkdownBody("And **summary**.".into()),
        ]
    );
    let rows = Rows::wrap(transcript, 80, &crate::theme::Theme::dark());
    let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
    assert!(row_texts.iter().any(|l| l == "Chart"));
    assert!(row_texts.iter().any(|l| l == "See image:"));
    assert!(row_texts.iter().any(|l| l == "[media image/png (img-1)]"));
    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "summary" && s.style.add_modifier.contains(Modifier::BOLD))
    }));
}

#[test]
fn md05_expanded_history_prelude_skill_task_notification_and_summary_isolation() {
    use super::{Rows, TranscriptSegment};
    use causa::kernel::BlockMeta;
    use ratatui::style::Modifier;
    use std::sync::Arc;

    let prelude = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::System, "# RawPrelude\n**not_bold_prelude**"),
        BlockMeta::from_source(tars_context::prelude::PRELUDE_BASE_SOURCE),
    );
    let skill = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<skill_content name=\"s1\" sha256=\"abc\"># RawSkill\n**not_bold_skill**</skill_content>",
        ),
        BlockMeta::from_source(tars_catalog::skills::SKILL_SOURCE),
    );
    let task_notif = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<task-notification agent_name=\"a1\" status=\"completed\"># RawTask\n**not_bold_task**</task-notification>",
        ),
        BlockMeta::from_source(tars_execution::events::TASK_NOTIFICATION_SOURCE),
    );
    // Real compaction summary blocks use Role::User + SUMMARY_SOURCE, yet are
    // assistant-written Markdown briefs and must render as Markdown when expanded.
    let summary_block = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "## Expanded Brief\n\n- **Goal**: ship"),
        BlockMeta::from_source(tars_context::compact::SUMMARY_SOURCE),
    );

    let transcript = Arc::new(Transcript::from_history_blocks(&[
        prelude,
        skill,
        task_notif,
        summary_block,
    ]));
    let md_segments: Vec<&str> = transcript
        .segments
        .iter()
        .filter_map(|s| match s {
            TranscriptSegment::MarkdownBody(b) => Some(b.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(md_segments, vec!["## Expanded Brief\n\n- **Goal**: ship"]);

    let rows = Rows::wrap(transcript, 80, &crate::theme::Theme::dark());
    let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
    assert!(row_texts.iter().any(|l| l == "# RawPrelude"));
    assert!(row_texts.iter().any(|l| l == "**not_bold_prelude**"));
    assert!(row_texts.iter().any(|l| l.contains("# RawSkill")));
    assert!(row_texts.iter().any(|l| l.contains("# RawTask")));
    assert!(row_texts.iter().any(|l| l == "Expanded Brief"));
    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "Goal" && s.style.add_modifier.contains(Modifier::BOLD))
    }));
}

#[test]
fn md08_tool_result_diff_expansion_and_styling() {
    use super::tools_detail_lines;
    use crate::theme::Theme;
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use ratatui::style::{Color, Modifier};
    let dark = Theme::dark();

    let call_id = causa::runtime::new_block_id();
    let call = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "edit_file",
            serde_json::json!({ "path": "src/lib.rs" }),
        )),
        BlockMeta::default(),
    );
    let res = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "path": "src/lib.rs",
                "action": "updated",
                "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old_line\n+new_line\n context\n",
            })),
        )),
        BlockMeta::default(),
    );
    let ctx = Context::from_blocks(vec![call, res]).unwrap();
    let transcript = Transcript::from_materials(&ctx, &[]);
    assert_eq!(transcript.tool_details.len(), 2);
    let detail = &transcript.tool_details[1];
    assert!(detail.contains("Diff (src/lib.rs):"), "{detail}");
    assert!(detail.contains("+new_line"), "{detail}");
    assert!(!detail.contains("\\n+new_line"), "{detail}");

    let styled = tools_detail_lines(
        &transcript.tool_details,
        &transcript.tool_detail_meta,
        80,
        &dark,
    );
    assert!(styled.iter().any(|l| {
        l.spans.iter().any(|s| {
            s.content.starts_with("Declaration ")
                && s.style.fg == Some(dark.accent)
                && s.style.add_modifier.contains(Modifier::BOLD)
        })
    }));
    assert!(styled.iter().any(|l| {
        l.spans.iter().any(|s| {
            s.content.starts_with("Result for ")
                && s.style.fg == Some(dark.accent)
                && s.style.add_modifier.contains(Modifier::BOLD)
        })
    }));
    assert!(styled.iter().any(|l| {
        l.spans.iter().any(|s| {
            s.content == "Diff (src/lib.rs):"
                && s.style.fg == Some(Color::Cyan)
                && s.style.add_modifier.contains(Modifier::BOLD)
        })
    }));
    assert!(styled.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "--- a/src/lib.rs" && s.style.fg == Some(dark.muted))
    }));
    assert!(styled.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "@@ -1,2 +1,2 @@" && s.style.fg == Some(Color::Cyan))
    }));
    assert!(styled.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "-old_line" && s.style.fg == Some(Color::Red))
    }));
    assert!(styled.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "+new_line" && s.style.fg == Some(Color::Green))
    }));
}

#[test]
fn mm08_transcript_and_history_view_render_media_badges_and_sanitize_controls() {
    use super::Rows;
    use crate::app::history::HistoryView;
    use causa::kernel::{
        BlockMeta, ContentPart, MediaRef, TextPayload, ToolCallPayload, ToolOutput,
        ToolResultPayload, ToolResultStatus,
    };
    use std::collections::HashSet;
    use std::sync::Arc;
    use tars_context::compact::{
        HistoryRecord, HistoryRecordEntry, HistoryTrigger, RangeReplacement, RewriteKind,
    };

    let valid_sha = "a".repeat(64);
    let valid_ref = format!("{}{valid_sha}", tars_context::media::MEDIA_REF_PREFIX);

    let user_text_and_img = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::User,
            parts: vec![
                ContentPart::Text(TextPayload::new("inspect this")),
                ContentPart::Media(MediaRef::new("image/png", &valid_ref).with_name("shot.png")),
            ],
        },
        BlockMeta::from_source("user"),
    );
    let user_image_only = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::User,
            parts: vec![ContentPart::Media(
                MediaRef::new(
                    "image/jpeg\x1b[31m\nspoof",
                    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==",
                )
                .with_name("bad\u{202e}\x1b[2J\r\nname.jpg"),
            )],
        },
        BlockMeta::from_source("user"),
    );

    let call_id = causa::runtime::new_block_id();
    let tool_call = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new("mcp_shot", serde_json::json!({}))),
        BlockMeta::default(),
    );
    let tool_res = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(
            ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({ "ok": true })),
            )
            .with_media(vec![
                MediaRef::new(
                    "image/webp",
                    "artifact:01933b4c-7f12-7000-8000-000000000001",
                )
                .with_name("mcp\x1b[33m\nsnap.webp"),
            ]),
        ),
        BlockMeta::default(),
    );

    let context = Context::from_blocks(vec![
        user_text_and_img.clone(),
        user_image_only.clone(),
        tool_call.clone(),
        tool_res.clone(),
    ])
    .unwrap();
    let transcript = Arc::new(Transcript::from_materials(&context, &[]));
    assert!(
        transcript
            .text
            .contains("inspect this\n[media image/png shot.png (media:sha256:aaaaaaaaaaaa…)]"),
        "{}",
        transcript.text
    );
    assert!(
        transcript.text.contains(
            "[media image/jpeg\\x1b[31m spoof bad\\u{202e}\\x1b[2J\\r name.jpg (data:<redacted>)]"
        ),
        "{}",
        transcript.text
    );
    assert!(
        transcript.text.contains(
            "[media image/webp mcp\\x1b[33m snap.webp (artifact:01933b4c-7f12-7000-8000-000000000001)]"
        ),
        "{}",
        transcript.text
    );
    assert!(!transcript.text.contains('\x1b'));
    assert!(!transcript.text.contains('\r'));
    assert!(!transcript.text.contains('\u{202e}'));
    assert!(!transcript.text.contains("iVBORw0KGgo"));

    let rows = Rows::wrap(transcript, 100, &crate::theme::Theme::dark());
    let joined: String = (0..rows.len())
        .map(|i| rows.row_text(i).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("[media image/png shot.png (media:sha256:aaaaaaaaaaaa…)]"));
    assert!(joined.contains("data:<redacted>"));
    assert!(joined.contains("artifact:01933b4c-7f12-7000-8000-000000000001"));

    // Verify HistoryView expansion renders the exact same sanitized badges for archived media.
    let brief = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "summary brief"),
        BlockMeta::from_source(tars_context::compact::SUMMARY_SOURCE),
    );
    let rec_id = "0190a000-0000-7000-8000-000000000099".to_owned();
    let record = HistoryRecord {
        format: "tars-history-v1.2".into(),
        conversation_id: "conv".into(),
        record_id: rec_id.clone(),
        created_at_ms: 1,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        estimate_before: 1000,
        estimate_after: 100,
        replacements: vec![RangeReplacement {
            range: 0..4,
            originals: vec![user_text_and_img, user_image_only, tool_call, tool_res],
            inserted_ids: vec![brief.id()],
        }],
    };
    let index = vec![HistoryRecordEntry {
        record_id: rec_id,
        created_at_ms: 1,
        trigger: HistoryTrigger::Manual,
        kind: RewriteKind::Summarize,
        removed_block_count: 4,
        inserted_block_ids: vec![brief.id()],
    }];
    let mut history_view = HistoryView::new();
    history_view.refresh(index, vec![brief], &HashSet::new(), &[Arc::new(record)]);
    let archived = history_view.display().unwrap();
    assert!(
        archived
            .text
            .contains("[media image/png shot.png (media:sha256:aaaaaaaaaaaa…)]"),
        "{}",
        archived.text
    );
    assert!(
        archived.text.contains(
            "[media image/webp mcp\\x1b[33m snap.webp (artifact:01933b4c-7f12-7000-8000-000000000001)]"
        ),
        "{}",
        archived.text
    );
    assert!(!archived.text.contains('\x1b'));
    assert!(!archived.text.contains("iVBORw0KGgo"));
}

#[test]
fn cc04_batched_tool_pairing_orders_cards_without_uuids_and_preserves_full_tools_panel() {
    use super::{Rows, TranscriptSegment};
    use crate::theme;
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use ratatui::style::Modifier;
    use std::sync::Arc;

    let call_a_id = causa::runtime::new_block_id();
    let call_b_id = causa::runtime::new_block_id();
    let unpaired_id = causa::runtime::new_block_id();
    let orphan_call_id = causa::runtime::new_block_id();

    let call_a = ContextBlock::new(
        call_a_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            serde_json::json!({"path": "src/lib.rs", "start_line": 10, "max_lines": 20}),
        )),
        BlockMeta::default(),
    );
    let call_b = ContextBlock::new(
        call_b_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "run_command",
            serde_json::json!({"command": "cargo test --bad"}),
        )),
        BlockMeta::default(),
    );
    let res_a = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_a_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "path": "src/lib.rs",
                "start_line": 10,
                "end_line": 29,
                "text": "line 10\nline 11\n",
            })),
        )),
        BlockMeta::default(),
    );
    let res_b = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_b_id,
            ToolResultStatus::Failed,
            ToolOutput::new(serde_json::json!({
                "exit_code": 2,
                "error": "unknown flag --bad",
            })),
        )),
        BlockMeta::default(),
    );
    let unpaired_call = ContextBlock::new(
        unpaired_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "write_file",
            serde_json::json!({"path": "unpaired.rs", "content": "fn main() {}"}),
        )),
        BlockMeta::default(),
    );
    let orphan_res = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            orphan_call_id,
            ToolResultStatus::UnknownOutcome,
            ToolOutput::new(serde_json::json!({"path": "orphan.txt"})),
        )),
        BlockMeta::default(),
    );

    let context = Context::from_blocks(vec![
        orphan_res,
        call_a,
        call_b,
        res_a,
        res_b,
        unpaired_call,
    ])
    .unwrap();
    let transcript = Arc::new(Transcript::from_materials(&context, &[]));

    // Main transcript must contain zero raw UUIDs.
    for id in [orphan_call_id, call_a_id, call_b_id, unpaired_id] {
        assert!(
            !transcript.text.contains(&id.0.to_string()),
            "UUID {} leaked into transcript.text: {}",
            id.0,
            transcript.text
        );
    }

    // `/tools` details keep all 6 blocks in exact order with full UUIDs.
    assert_eq!(transcript.tool_details.len(), 6);
    assert!(transcript.tool_details[0].contains(&orphan_call_id.0.to_string()));
    assert!(transcript.tool_details[1].contains(&call_a_id.0.to_string()));
    assert!(transcript.tool_details[2].contains(&call_b_id.0.to_string()));
    assert!(transcript.tool_details[3].contains(&call_a_id.0.to_string()));
    assert!(transcript.tool_details[4].contains(&call_b_id.0.to_string()));
    assert!(transcript.tool_details[5].contains(&unpaired_id.0.to_string()));

    // Batched pairing emits exactly 4 ToolCard segments in call order (plus leading orphan).
    let cards: Vec<_> = transcript
        .segments
        .iter()
        .filter_map(|s| match s {
            TranscriptSegment::ToolCard(card) => Some(card),
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 4);
    assert_eq!(cards[0].title, "Result");
    assert_eq!(cards[1].title, "Read");
    assert_eq!(cards[2].title, "Bash");
    assert_eq!(cards[3].title, "Write");

    let dark = theme::Theme::dark();
    let rows = Rows::wrap(transcript.clone(), 100, &dark);
    let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
    assert!(
        row_texts
            .iter()
            .any(|l| l == "▸ Read  src/lib.rs:10-29 · 2 lines"),
        "{row_texts:?}"
    );
    assert!(
        row_texts
            .iter()
            .any(|l| l == "✗ Bash  cargo test --bad · exit 2 · failed"),
        "{row_texts:?}"
    );
    assert!(
        row_texts
            .iter()
            .any(|l| l == "  │ Error: unknown flag --bad"),
        "{row_texts:?}"
    );
    assert!(
        row_texts.iter().any(|l| l == "○ Write  unpaired.rs"),
        "{row_texts:?}"
    );
    assert!(
        row_texts
            .iter()
            .any(|l| l == "  │ Interrupted before completion"),
        "{row_texts:?}"
    );
    assert!(
        row_texts
            .iter()
            .any(|l| l == "? Result  orphan.txt · Execution result unknown"),
        "{row_texts:?}"
    );

    // Verify glyph & rail styling in Rows.
    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "▸ " && s.style.fg == Some(dark.ok))
            && l.spans
                .iter()
                .any(|s| s.content == "Read" && s.style.add_modifier.contains(Modifier::BOLD))
    }));
    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "✗ " && s.style.fg == Some(dark.err))
    }));
    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == "○ " && s.style.fg == Some(dark.warn))
    }));
    assert!(rows.lines.iter().any(|l| {
        l.spans
            .iter()
            .any(|s| s.content == theme::RAIL_PREFIX && s.style.fg == Some(dark.muted))
    }));
}

#[test]
fn successful_tool_batch_folds_into_one_activity_sentence() {
    use super::{Rows, ToolCardTone, TranscriptSegment};
    use crate::theme;
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use std::sync::Arc;

    let read_a = causa::runtime::new_block_id();
    let read_b = causa::runtime::new_block_id();
    let find = causa::runtime::new_block_id();
    let failed = causa::runtime::new_block_id();
    let blocks = vec![
        ContextBlock::new(
            read_a,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "src/a.rs"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            read_b,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "src/b.rs"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            find,
            BlockContent::ToolCall(ToolCallPayload::new(
                "find_files",
                serde_json::json!({"pattern": "*.rs"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            failed,
            BlockContent::ToolCall(ToolCallPayload::new(
                "run_command",
                serde_json::json!({"command": "false"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                read_a,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({"path": "src/a.rs", "text": "a\n"})),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                read_b,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({"path": "src/b.rs", "text": "b\n"})),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                find,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({"files": ["src/a.rs", "src/b.rs"]})),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                failed,
                ToolResultStatus::Failed,
                ToolOutput::new(serde_json::json!({"exit_code": 1})),
            )),
            BlockMeta::default(),
        ),
    ];
    let context = Context::from_blocks(blocks).unwrap();
    let transcript = Arc::new(Transcript::from_materials(&context, &[]));

    let activity = transcript
        .segments
        .iter()
        .find_map(|segment| match segment {
            TranscriptSegment::Activity(activity) => Some(activity),
            _ => None,
        })
        .expect("successful batch folds into one activity");
    assert_eq!(activity.parts.len(), 2, "{activity:?}");
    assert_eq!(activity.parts[0].verb, "Explored");
    assert_eq!(activity.parts[0].count, 2);
    assert_eq!(activity.parts[0].noun, "files");
    assert_eq!(activity.parts[1].verb, "Searched");
    assert_eq!(activity.parts[1].count, 1);
    assert_eq!(activity.parts[1].noun, "search");

    // A failed call in the same batch stays a card; only successes fold.
    assert!(transcript.segments.iter().any(
        |segment| matches!(segment, TranscriptSegment::ToolCard(card) if card.tone == ToolCardTone::Err)
    ));
    // The plain-text projection keeps per-call detail for copy/export.
    assert!(transcript.text.contains("▸ Read  src/a.rs"));
    assert!(transcript.text.contains("▸ Find  *.rs"));

    let dark = theme::Theme::dark();
    let rows = Rows::wrap(transcript, 80, &dark);
    let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
    assert!(
        row_texts
            .iter()
            .any(|line| line == "◆ Explored 2 files, 1 search"),
        "{row_texts:?}"
    );
    let line = rows
        .lines
        .iter()
        .find(|line| line.spans.iter().any(|span| span.content == "Explored"))
        .unwrap();
    assert!(
        line.spans
            .iter()
            .any(|span| span.content == "◆ " && span.style.fg == Some(dark.accent))
    );
    assert!(
        line.spans
            .iter()
            .any(|span| span.content == "Explored" && span.style.fg == Some(dark.primary))
    );
    assert!(
        line.spans
            .iter()
            .any(|span| span.content.contains("files") && span.style.fg == Some(dark.muted))
    );
}

#[test]
fn cc05_inline_diff_paths_truncation_sanitization_and_zero_disk_reads() {
    use super::{MAX_INLINE_DIFF_LINES, Rows};
    use crate::theme;
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use std::sync::Arc;

    // Path 1: explicit `"diff"` with ANSI/BiDi/tab controls in path & diff lines.
    let c1 = causa::runtime::new_block_id();
    let call_1 = ContextBlock::new(
        c1,
        BlockContent::ToolCall(ToolCallPayload::new(
            "edit_file",
            serde_json::json!({"path": "src/evil\x1b[31m\u{202e}.rs"}),
        )),
        BlockMeta::default(),
    );
    let res_1 = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            c1,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "path": "src/evil\x1b[31m\u{202e}.rs",
                "lines_added": 1,
                "lines_removed": 1,
                "diff": "@@ -1,3 +1,3 @@\n context\tline\n-old\x1b[31m\n+new\u{202e}\n",
            })),
        )),
        BlockMeta::default(),
    );

    // Path 2: `edit_file` without `"diff"` field -> synthesized from `edits`.
    let c2 = causa::runtime::new_block_id();
    let call_2 = ContextBlock::new(
        c2,
        BlockContent::ToolCall(ToolCallPayload::new(
            "edit_file",
            serde_json::json!({
                "path": "/nonexistent/synth.rs",
                "edits": [{
                    "old_text": "ctx1\nctx2\nctx3\nold_val\nctx4",
                    "new_text": "ctx1\nctx2\nctx3\nnew_val\nctx4",
                }]
            }),
        )),
        BlockMeta::default(),
    );
    let res_2 = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            c2,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "path": "/nonexistent/synth.rs",
                "action": "updated",
                "lines_added": 1,
                "lines_removed": 1,
            })),
        )),
        BlockMeta::default(),
    );

    // Path 3: `write_file` `created` with > MAX_INLINE_DIFF_LINES (16 lines -> 12 + notice).
    let c3 = causa::runtime::new_block_id();
    let created_body = (1..=16)
        .map(|i| format!("line_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let call_3 = ContextBlock::new(
        c3,
        BlockContent::ToolCall(ToolCallPayload::new(
            "write_file",
            serde_json::json!({"path": "/nonexistent/new_file.rs", "content": created_body}),
        )),
        BlockMeta::default(),
    );
    let res_3 = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            c3,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "path": "/nonexistent/new_file.rs",
                "action": "created",
                "lines_added": 16,
                "lines_removed": 0,
            })),
        )),
        BlockMeta::default(),
    );

    // Counterexample: `write_file` `updated` without `"diff"` never touches disk and emits no fake diff.
    let c4 = causa::runtime::new_block_id();
    let call_4 = ContextBlock::new(
        c4,
        BlockContent::ToolCall(ToolCallPayload::new(
            "write_file",
            serde_json::json!({"path": "/nonexistent/never_read.rs", "content": "overwritten"}),
        )),
        BlockMeta::default(),
    );
    let res_4 = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            c4,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "path": "/nonexistent/never_read.rs",
                "action": "updated",
                "lines_added": 2,
                "lines_removed": 1,
            })),
        )),
        BlockMeta::default(),
    );

    let context = Context::from_blocks(vec![
        call_1, res_1, call_2, res_2, call_3, res_3, call_4, res_4,
    ])
    .unwrap();
    let transcript = Arc::new(Transcript::from_materials(&context, &[]));
    assert!(!transcript.text.contains('\x1b'));
    assert!(!transcript.text.contains('\u{202e}'));
    assert!(!transcript.text.contains('\t'));

    let dark = theme::Theme::dark();
    let rows = Rows::wrap(transcript, 120, &dark);
    let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();

    // Path 1 escaping + highlighting order: prefix is MUTED, @@ is ACCENT, context is MUTED, - is ERR, + is OK.
    assert!(
        row_texts.iter().any(|l| l == "  │  context    line"),
        "{row_texts:?}"
    );
    assert!(
        row_texts.iter().any(|l| l == "  │ -old\\x1b[31m"),
        "{row_texts:?}"
    );
    assert!(
        row_texts.iter().any(|l| l == "  │ +new\\u{202e}"),
        "{row_texts:?}"
    );
    let hunk_row = rows
        .lines
        .iter()
        .find(|l| l.spans.iter().any(|s| s.content == "@@ -1,3 +1,3 @@"))
        .expect("hunk row");
    assert_eq!(hunk_row.spans[0].content, theme::RAIL_PREFIX);
    assert_eq!(hunk_row.spans[0].style.fg, Some(dark.muted));
    assert_eq!(hunk_row.spans[1].style.fg, Some(dark.accent));

    let (ctx_row, _) = rows
        .lines
        .iter()
        .zip(&row_texts)
        .find(|(_, text)| *text == "  │  context    line")
        .expect("context row");
    assert_eq!(ctx_row.spans[0].style.fg, Some(dark.muted));
    assert!(
        ctx_row.spans[1..]
            .iter()
            .all(|s| s.style.fg == Some(dark.muted))
    );

    let minus_row = rows
        .lines
        .iter()
        .find(|l| l.spans.iter().any(|s| s.content == "-old\\x1b[31m"))
        .expect("minus row");
    assert_eq!(minus_row.spans[1].style.fg, Some(dark.err));

    let plus_row = rows
        .lines
        .iter()
        .find(|l| l.spans.iter().any(|s| s.content == "+new\\u{202e}"))
        .expect("plus row");
    assert_eq!(plus_row.spans[1].style.fg, Some(dark.ok));

    // Path 2 synthesized diff keeps max 2 leading context lines (`ctx2`, `ctx3`, not `ctx1`).
    assert!(
        !row_texts.iter().any(|l| l.contains("ctx1")),
        "{row_texts:?}"
    );
    assert!(
        row_texts.iter().any(|l| l == "  │ -old_val"),
        "{row_texts:?}"
    );
    assert!(
        row_texts.iter().any(|l| l == "  │ +new_val"),
        "{row_texts:?}"
    );

    // Path 3 caps at MAX_INLINE_DIFF_LINES (12) and appends overflow notice.
    assert_eq!(MAX_INLINE_DIFF_LINES, 12);
    assert!(
        row_texts.iter().any(|l| l == "  │ +line_12"),
        "{row_texts:?}"
    );
    assert!(
        !row_texts.iter().any(|l| l == "  │ +line_13"),
        "{row_texts:?}"
    );
    assert!(
        row_texts
            .iter()
            .any(|l| l == "  │ … +4 more lines (Ctrl+O to expand)"),
        "{row_texts:?}"
    );

    // Path 4 updated write_file without diff renders summary header only.
    assert!(
        row_texts
            .iter()
            .any(|l| l == "▸ Write  /nonexistent/never_read.rs · updated · +2 -1"),
        "{row_texts:?}"
    );
    assert!(!row_texts.iter().any(|l| l.contains("+overwritten")));
}

#[test]
fn cc04_spilled_and_cleared_preview_markers_preserved() {
    use causa::kernel::{
        ArtifactKind, ArtifactRef, BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus,
    };

    let c_spilled = causa::runtime::new_block_id();
    let c_cleared = causa::runtime::new_block_id();
    let mut spilled_out = ToolOutput::new(serde_json::json!({"exit_code": 0, "output": "head"}));
    spilled_out.artifact = Some(ArtifactRef::new(
        "artifact:abc",
        9000,
        ArtifactKind::FullOutput,
        true,
    ));
    let mut cleared_out = ToolOutput::new(serde_json::Value::String(
        "[cleared tool_result: read_file]".into(),
    ));
    cleared_out.artifact = Some(ArtifactRef::new(
        "rec-1/block-1",
        5000,
        ArtifactKind::FullOutput,
        true,
    ));
    let blocks = vec![
        ContextBlock::new(
            c_spilled,
            BlockContent::ToolCall(ToolCallPayload::new(
                "run_command",
                serde_json::json!({"command": "cat big.log"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c_spilled,
                ToolResultStatus::Succeeded,
                spilled_out,
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            c_cleared,
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path": "old.rs"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c_cleared,
                ToolResultStatus::Succeeded,
                cleared_out,
            )),
            BlockMeta::default(),
        ),
    ];
    let ctx = Context::from_blocks(blocks).unwrap();
    let tr = Transcript::from_materials(&ctx, &[]);
    assert!(tr.text.contains("spilled preview (Ctrl+O)"), "{}", tr.text);
    assert!(tr.text.contains("cleared preview (Ctrl+O)"), "{}", tr.text);
    assert!(
        tr.text.contains("[cleared tool_result: read_file]"),
        "{}",
        tr.text
    );
    assert!(tr.tool_artifacts[1].is_some());
    assert!(tr.tool_artifacts[3].is_some());
}

#[test]
fn cc04_write_file_untrusted_action_sanitizes_all_rendered_spans() {
    use super::Rows;
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use std::sync::Arc;

    let call_id = causa::runtime::new_block_id();
    let blocks = vec![
        ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "write_file",
                serde_json::json!({"path": "out\x1b[31m\u{202e}.txt"}),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "out\x1b[31m\u{202e}.txt",
                    "action": "created\x1b[31m\u{202e}\n\t",
                    "lines_added": 2,
                    "lines_removed": 0,
                })),
            )),
            BlockMeta::default(),
        ),
    ];
    let ctx = Context::from_blocks(blocks).unwrap();
    let tr = Arc::new(Transcript::from_materials(&ctx, &[]));
    let rows = Rows::wrap(tr.clone(), 120, &crate::theme::Theme::dark());

    let forbidden = [
        '\x1b', '\r', '\0', '\x07', '\x08', '\x0c', '\x7f', '\t', '\n', '\u{061c}', '\u{200e}',
        '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}',
        '\u{2067}', '\u{2068}', '\u{2069}', '\u{2028}', '\u{2029}',
    ];
    assert!(!rows.lines.is_empty());
    for (row_idx, line) in rows.lines.iter().enumerate() {
        let row_text = rows.row_text(row_idx).unwrap();
        let joined: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(row_text, joined);
        for span in &line.spans {
            for &ch in &forbidden {
                assert!(
                    !span.content.contains(ch),
                    "row {row_idx} span {:?} leaked forbidden char {ch:?}",
                    span.content
                );
            }
        }
    }
    assert!(tr.text.contains("created\\x1b[31m\\u{202e}"), "{}", tr.text);
}

#[test]
fn cc04_out_of_order_result_before_call_never_emits_duplicate_result_card() {
    use super::{Rows, TranscriptSegment};
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use std::sync::Arc;

    let call_id = causa::runtime::new_block_id();
    let result_first = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({
                "path": "src/out_of_order.rs",
                "text": "line1\nline2\n",
            })),
        )),
        BlockMeta::default(),
    );
    let call_second = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            serde_json::json!({"path": "src/out_of_order.rs"}),
        )),
        BlockMeta::default(),
    );

    let ctx = Context::from_blocks(vec![result_first, call_second]).unwrap();
    let tr = Arc::new(Transcript::from_materials(&ctx, &[]));
    assert_eq!(tr.tool_details.len(), 2);

    let cards: Vec<_> = tr
        .segments
        .iter()
        .filter_map(|s| match s {
            TranscriptSegment::ToolCard(card) => Some(card),
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0].title, "Result");
    assert_eq!(cards[1].title, "Read");
    assert_eq!(cards[1].summary, None);

    let rows = Rows::wrap(tr.clone(), 100, &crate::theme::Theme::dark());
    let row_texts: Vec<String> = (0..rows.len()).map(|i| rows.row_text(i).unwrap()).collect();
    assert_eq!(
        row_texts
            .iter()
            .filter(|l| l.contains("src/out_of_order.rs"))
            .count(),
        2
    );
    assert!(
        row_texts
            .iter()
            .any(|l| l.starts_with("▸ Result  src/out_of_order.rs · ")),
        "{row_texts:?}"
    );
    assert!(
        row_texts.iter().any(|l| l == "○ Read  src/out_of_order.rs"),
        "{row_texts:?}"
    );
    assert!(
        row_texts
            .iter()
            .any(|l| l == "  │ Interrupted before completion"),
        "{row_texts:?}"
    );
}

#[test]
fn cc05_narrow_width_tool_card_wrap_with_cjk_and_emoji_preserves_row_text() {
    use super::Rows;
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };
    use std::sync::Arc;

    let call_id = causa::runtime::new_block_id();
    let blocks = vec![
        ContextBlock::new(
            call_id,
            BlockContent::ToolCall(ToolCallPayload::new(
                "edit_file",
                serde_json::json!({
                    "path": "文档/测试🚀.rs",
                    "edits": [{
                        "old_text": "旧代码😀",
                        "new_text": "新代码👩‍💻",
                    }],
                }),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                call_id,
                ToolResultStatus::Succeeded,
                ToolOutput::new(serde_json::json!({
                    "path": "文档/测试🚀.rs",
                    "action": "updated",
                    "lines_added": 1,
                    "lines_removed": 1,
                })),
            )),
            BlockMeta::default(),
        ),
    ];
    let ctx = Context::from_blocks(blocks).unwrap();
    let tr = Arc::new(Transcript::from_materials(&ctx, &[]));

    for width in 1u16..=4 {
        let rows = Rows::wrap(tr.clone(), width, &crate::theme::Theme::dark());
        assert!(!rows.is_empty());
        let mut combined = String::new();
        for i in 0..rows.len() {
            let row_text = rows.row_text(i).unwrap();
            let line = rows.line(i).unwrap();
            let from_spans: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            assert_eq!(row_text, from_spans);
            if width >= 2 {
                assert!(
                    line.width() <= usize::from(width),
                    "width {width} exceeded by row {i}: {row_text:?} (width={})",
                    line.width()
                );
            }
            combined.push_str(&row_text);
        }
        assert!(combined.contains("文档"), "width {width}: {combined}");
        assert!(combined.contains("🚀"), "width {width}: {combined}");
        assert!(combined.contains("旧代码"), "width {width}: {combined}");
        assert!(combined.contains("新代码"), "width {width}: {combined}");
    }
}

#[test]
fn bf05_sealed_only_assistant_blocks_omit_orphan_bullet_and_keep_mixed_blocks() {
    use super::{Rows, TranscriptSegment};
    use causa::kernel::{BlockMeta, ContentPart, SealedPart, TextPayload};
    use std::sync::Arc;

    let sealed_none = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![ContentPart::Sealed(SealedPart::new(
                "openai_responses",
                serde_json::json!({"encrypted_content": "opaque-1"}),
            ))],
        },
        BlockMeta::default(),
    );
    let sealed_asst = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![ContentPart::Sealed(SealedPart::new(
                "anthropic_messages",
                serde_json::json!({"thinking": "opaque-2"}),
            ))],
        },
        BlockMeta::from_source("assistant"),
    );
    let mixed = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![
                ContentPart::Sealed(SealedPart::new(
                    "openai_responses",
                    serde_json::json!({"encrypted_content": "opaque-3"}),
                )),
                ContentPart::Text(TextPayload::new("Visible answer")),
            ],
        },
        BlockMeta::default(),
    );
    let ctx = Context::from_blocks(vec![sealed_none, sealed_asst, mixed]).unwrap();
    let tr = Arc::new(Transcript::from_materials(&ctx, &[]));
    assert_eq!(
        tr.segments,
        vec![
            TranscriptSegment::AssistantHeader,
            TranscriptSegment::MarkdownBody("Visible answer".into()),
        ]
    );
    let rows = Rows::wrap(tr, 80, &crate::theme::Theme::dark());
    let non_empty: Vec<String> = (0..rows.len())
        .map(|i| rows.row_text(i).unwrap())
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(non_empty, vec!["Visible answer"]);
}

#[test]
fn sr09_system_reminder_renders_folded_muted_notice_and_expanded_header_never_user_bubble() {
    use super::TranscriptSegment;
    use causa::kernel::{BlockMeta, Role};

    let single_kind = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<system-reminder>\n[permission-mode]\nMode switched to workspace-access\x1b[31m.\n</system-reminder>",
        ),
        BlockMeta::from_source(tars_kernel::sources::SYSTEM_REMINDER_SOURCE),
    );
    let multi_kind = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<system-reminder>\n[permission-mode]\nRevoked.\n\n[budget-limit]\nFinal round.\n</system-reminder>",
        ),
        BlockMeta::from_source(tars_kernel::sources::SYSTEM_REMINDER_SOURCE),
    );
    let kindless_scoped = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(
            Role::User,
            "<system-reminder>\nplain reminder without header\n</system-reminder>",
        ),
        BlockMeta::from_source("tars:system-reminder:lsp"),
    );
    let real_user = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(Role::User, "Hello TARS"),
        BlockMeta::from_source("user"),
    );
    let ctx =
        Context::from_blocks(vec![single_kind, multi_kind, kindless_scoped, real_user]).unwrap();

    // 1. Default collapsed view (`collapse_prelude = true`).
    let folded = Transcript::from_materials(&ctx, &[]);
    assert_eq!(
        folded.segments,
        vec![
            TranscriptSegment::MutedNotice("● System reminder (permission-mode) · folded".into()),
            TranscriptSegment::MutedNotice(
                "● System reminder (permission-mode, budget-limit) · folded".into()
            ),
            TranscriptSegment::MutedNotice("● System reminder · folded".into()),
            TranscriptSegment::UserTurn("Hello TARS".into()),
        ]
    );
    assert!(!folded.text.contains("Mode switched"));
    assert!(!folded.text.contains("plain reminder without header"));
    assert_eq!(
        folded
            .segments
            .iter()
            .filter(|seg| matches!(seg, TranscriptSegment::UserTurn(_)))
            .count(),
        1
    );

    // 2. Expanded view (`collapse_prelude = false`): RoleHeader + escaped PlainBody, never a user turn block.
    let expanded = Transcript::build(ctx.blocks(), true, false);
    assert_eq!(
        expanded
            .segments
            .iter()
            .filter(|seg| matches!(seg, TranscriptSegment::UserTurn(_)))
            .count(),
        1,
        "system reminders must never render as a user turn block"
    );
    assert!(expanded.segments.contains(&TranscriptSegment::RoleHeader(
        "● System reminder · tars:system-reminder".into()
    )));
    assert!(expanded.segments.contains(&TranscriptSegment::RoleHeader(
        "● System reminder · tars:system-reminder:lsp".into()
    )));
    assert!(expanded.segments.iter().any(|seg| matches!(
        seg,
        TranscriptSegment::PlainBody(body)
            if body.contains("Mode switched to workspace-access\\x1b[31m.") && !body.contains('\x1b')
    )));
    assert!(!expanded.segments.iter().any(|seg| matches!(
        seg,
        TranscriptSegment::MarkdownBody(body) if body.contains("Mode switched")
    )));
}

#[test]
fn pt01_extracts_thinking_from_sealed_protocol_shapes_and_skips_residue() {
    use causa::kernel::{BlockMeta, Role, SealedPart, TextPayload};
    use serde_json::json;

    fn assistant(parts: Vec<ContentPart>) -> ContextBlock {
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts,
            },
            BlockMeta::from_source("assistant"),
        )
    }

    let ctx = Context::from_blocks(vec![
        assistant(vec![
            ContentPart::Sealed(SealedPart::new(
                "anthropic_messages",
                json!({"type": "thinking", "thinking": "anthropic step", "signature": "sig"}),
            )),
            ContentPart::Sealed(SealedPart::new(
                "anthropic_messages",
                json!({"type": "redacted_thinking", "data": "ciphertext"}),
            )),
            ContentPart::Text(TextPayload::new("Answer A")),
        ]),
        assistant(vec![ContentPart::Sealed(SealedPart::new(
            "openai_chat_completions",
            json!({"reasoning_content": "chat step", "content": null}),
        ))]),
        assistant(vec![ContentPart::Sealed(SealedPart::new(
            "openai_chat_completions",
            json!({"content": null}),
        ))]),
        assistant(vec![ContentPart::Sealed(SealedPart::new(
            "openai_responses",
            json!({
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "responses step"}],
                "encrypted_content": "opaque",
            }),
        ))]),
        assistant(vec![ContentPart::Sealed(SealedPart::new(
            "openai_responses",
            json!({"type": "reasoning", "encrypted_content": "opaque"}),
        ))]),
        assistant(vec![ContentPart::Sealed(SealedPart::new(
            "some_other_format",
            json!({"thinking": "must stay invisible"}),
        ))]),
    ])
    .unwrap();

    let transcript = Transcript::from_materials(&ctx, &[]);
    let thinking: Vec<&ThinkingSegment> = transcript
        .segments
        .iter()
        .filter_map(|segment| match segment {
            TranscriptSegment::Thinking(item) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(thinking.len(), 5, "{:?}", transcript.segments);
    assert_eq!(thinking[0].kind, ThinkingKind::Text);
    assert_eq!(thinking[0].body, "anthropic step");
    assert_eq!(thinking[1].kind, ThinkingKind::Redacted);
    assert!(thinking[1].body.is_empty());
    assert_eq!(thinking[2].kind, ThinkingKind::Text);
    assert_eq!(thinking[2].body, "chat step");
    assert_eq!(thinking[3].kind, ThinkingKind::Text);
    assert_eq!(thinking[3].body, "responses step");
    assert_eq!(thinking[4].kind, ThinkingKind::Encrypted);
    assert!(thinking[4].body.is_empty());
    assert!(transcript.text.contains("Answer A"));
    for hidden in [
        "anthropic step",
        "chat step",
        "responses step",
        "must stay invisible",
    ] {
        assert!(!transcript.text.contains(hidden), "{hidden}");
    }
    // The Chat `{"content": null}` residue and the unknown format produce no
    // placeholder row or empty bullet.
    assert_eq!(
        transcript
            .segments
            .iter()
            .filter(|segment| matches!(segment, TranscriptSegment::RoleHeader(_)))
            .count(),
        0,
        "{:?}",
        transcript.segments
    );
}

#[test]
fn pt02_interleaved_rounds_keep_each_thinking_before_its_tool_round() {
    use causa::kernel::{
        BlockMeta, Role, SealedPart, TextPayload, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus,
    };
    use serde_json::json;

    fn thinking(text: &str) -> ContentPart {
        ContentPart::Sealed(SealedPart::new(
            "anthropic_messages",
            json!({"type": "thinking", "thinking": text}),
        ))
    }

    let user = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::User,
            parts: vec![ContentPart::Text(TextPayload::new("do it"))],
        },
        BlockMeta::from_source("user"),
    );
    let call_id = causa::runtime::new_block_id();
    let first = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![thinking("round one")],
        },
        BlockMeta::from_source("assistant"),
    );
    let call = ContextBlock::new(
        call_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            json!({"path": "notes.txt"}),
        )),
        BlockMeta::default(),
    );
    let result = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(json!({"content": "ok"})),
        )),
        BlockMeta::default(),
    );
    let second = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![
                thinking("round two"),
                ContentPart::Text(TextPayload::new("final answer")),
            ],
        },
        BlockMeta::from_source("assistant"),
    );

    let transcript = Transcript::from_materials(
        &Context::from_blocks(vec![user, first, call, result, second]).unwrap(),
        &[],
    );
    let position = |needle: &str| {
        transcript
            .segments
            .iter()
            .position(|segment| match segment {
                TranscriptSegment::Thinking(item) => item.body.contains(needle),
                TranscriptSegment::ToolCard(card) => card.title.contains(needle),
                TranscriptSegment::MarkdownBody(body) => body.contains(needle),
                _ => false,
            })
            .unwrap_or_else(|| panic!("missing {needle} in {:?}", transcript.segments))
    };
    let ep1_thinking = position("round one");
    let ep1_thinking_two = position("round two");
    let tool_card = position("Read");
    let final_text = position("final answer");
    // Both unspoken thinking chunks merge at the top of the Episode above indented Read.
    assert_eq!(ep1_thinking, ep1_thinking_two);
    assert!(ep1_thinking < tool_card && tool_card < final_text);
    assert!(matches!(
        &transcript.segments[tool_card],
        TranscriptSegment::ToolCard(card) if card.indented
    ));

    // Speaking mid-turn closes Episode 1 and opens a fresh Episode 2 afterward.
    let spoken = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![
                thinking("before speech"),
                ContentPart::Text(TextPayload::new("mid update")),
            ],
        },
        BlockMeta::from_source("assistant"),
    );
    let call_two_id = causa::runtime::new_block_id();
    let after_speech_thought = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![thinking("episode two")],
        },
        BlockMeta::from_source("assistant"),
    );
    let call_two = ContextBlock::new(
        call_two_id,
        BlockContent::ToolCall(ToolCallPayload::new(
            "read_file",
            serde_json::json!({"path": "other.txt"}),
        )),
        BlockMeta::default(),
    );
    let res_two = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::ToolResult(ToolResultPayload::new(
            call_two_id,
            ToolResultStatus::Succeeded,
            ToolOutput::new(serde_json::json!({"content": "ok"})),
        )),
        BlockMeta::default(),
    );
    let split_ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Text(TextPayload::new("go"))],
            },
            BlockMeta::from_source("user"),
        ),
        spoken,
        after_speech_thought,
        call_two,
        res_two,
    ])
    .unwrap();
    let split_tr = Transcript::from_materials(&split_ctx, &[]);
    let before_pos = split_tr
        .segments
        .iter()
        .position(
            |s| matches!(s, TranscriptSegment::Thinking(t) if t.body.contains("before speech")),
        )
        .unwrap();
    let mid_pos = split_tr
        .segments
        .iter()
        .position(|s| matches!(s, TranscriptSegment::MarkdownBody(b) if b.contains("mid update")))
        .unwrap();
    let ep2_pos = split_tr
        .segments
        .iter()
        .position(|s| matches!(s, TranscriptSegment::Thinking(t) if t.body.contains("episode two")))
        .unwrap();
    let tool2_pos = split_tr
        .segments
        .iter()
        .position(|s| matches!(s, TranscriptSegment::ToolCard(c) if c.indented))
        .unwrap();
    assert!(before_pos < mid_pos && mid_pos < ep2_pos && ep2_pos < tool2_pos);
}

#[test]
fn pt03_folded_header_expands_into_a_bounded_scrollable_block() {
    let block_id = causa::runtime::new_block_id();
    let body = (0..30)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let transcript = Arc::new(Transcript {
        segments: vec![
            TranscriptSegment::Thinking(ThinkingSegment {
                block_id,
                body,
                kind: ThinkingKind::Text,
            }),
            TranscriptSegment::MarkdownBody("answer".into()),
        ],
        ..Default::default()
    });
    let theme = crate::theme::Theme::dark();
    let mut state = ThinkingState::default();

    let rows = Rows::wrap_with_thinking(transcript.clone(), 80, &theme, &state);
    let collapsed: Vec<String> = (0..rows.len())
        .map(|index| rows.row_text(index).unwrap_or_default())
        .collect();
    assert!(collapsed[0].starts_with("◇ Thought (~"));
    assert!(collapsed[0].contains("token"));
    assert!(collapsed[0].ends_with("▸"), "{}", collapsed[0]);
    assert!(!collapsed.iter().any(|row| row.contains("line 0")));
    assert_eq!(
        rows.hit(0),
        Some(RowHit {
            block_id,
            header: true
        })
    );
    assert_eq!(rows.hit(rows.len() - 1), None, "separator stays untagged");

    state.toggle(block_id);
    let rows = Rows::wrap_with_thinking(transcript.clone(), 80, &theme, &state);
    let expanded: Vec<String> = (0..rows.len())
        .map(|index| rows.row_text(index).unwrap_or_default())
        .collect();
    assert!(expanded[0].contains("1-12/30"), "{}", expanded[0]);
    assert!(expanded[0].ends_with("▾"), "{}", expanded[0]);
    assert_eq!(rows.thinking_total(block_id), Some(30));
    let visible: Vec<&String> = expanded
        .iter()
        .filter(|row| row.trim_start().starts_with("line "))
        .collect();
    assert_eq!(visible.len(), MAX_THINKING_ROWS);
    assert!(visible[0].contains("line 0"));
    assert!(rows.hit(0).unwrap().header);
    assert!(!rows.hit(1).unwrap().header);

    state.scroll_by(block_id, 6, 30);
    let rows = Rows::wrap_with_thinking(transcript.clone(), 80, &theme, &state);
    let scrolled = rows.row_text(0).unwrap_or_default();
    assert!(scrolled.contains("7-18/30"), "{scrolled}");
    assert!(rows.row_text(1).unwrap_or_default().contains("line 6"));
}

#[test]
fn er04_material_repair_renders_quiet_muted_summary_collapsed_and_raw_when_expanded() {
    let payload = serde_json::json!({
        "application": "tars",
        "action": "material_repair",
        "removed_declaration_ids": ["01a2-1", "01a2-2"],
        "adopted_original_result_ids": [],
        "cleaned_orphan_thinking_count": 1,
        "side_effect_caution": "Verify workspace before retrying."
    });
    let repair_block = ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::text(causa::kernel::Role::System, payload.to_string()),
        causa::kernel::BlockMeta::from_source("application:tars:material-repair"),
    );
    let ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(causa::kernel::Role::User, "hi"),
            causa::kernel::BlockMeta::from_source("user"),
        ),
        repair_block,
    ])
    .unwrap();

    let folded = Transcript::from_materials(&ctx, &[]);
    assert_eq!(
        folded.segments,
        vec![
            TranscriptSegment::UserTurn("hi".into()),
            TranscriptSegment::MutedNotice(
                "● Session repaired · removed 2 call(s), cleaned 1 orphan thinking".into()
            ),
            TranscriptSegment::MutedNotice(
                "⚠ Interrupted write, command, or external calls may have had effects; verify workspace state before continuing".into()
            ),
        ]
    );
    assert!(!folded.text.contains("removed_declaration_ids"));

    let expanded = Transcript::from_history_blocks(ctx.blocks());
    assert!(expanded.text.contains("removed_declaration_ids"));
}

#[test]
fn ep04_worked_divider_requires_live_timing_and_tools() {
    use causa::kernel::{
        BlockMeta, Role, SealedPart, TextPayload, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus,
    };
    use serde_json::json;

    let theme = crate::theme::Theme::dark();
    let thinking = ContentPart::Sealed(SealedPart::new(
        "anthropic_messages",
        json!({"type": "thinking", "thinking": "check"}),
    ));

    // 1. Thinking -> Answer with zero tools never emits EpisodeWorked.
    let no_tools_ctx = Context::from_blocks(vec![ContextBlock::new(
        causa::runtime::new_block_id(),
        BlockContent::Message {
            role: Role::Assistant,
            parts: vec![thinking.clone(), ContentPart::Text(TextPayload::new("hi"))],
        },
        BlockMeta::from_source("assistant"),
    )])
    .unwrap();
    let no_tools_tr = Arc::new(Transcript::from_materials(&no_tools_ctx, &[]));
    assert!(
        !no_tools_tr
            .segments
            .iter()
            .any(|s| matches!(s, TranscriptSegment::EpisodeWorked { .. }))
    );

    // 2. Episode with tools emits EpisodeWorked, stays silent when cold (no live timing),
    //    and renders `─ Worked for X.Xs ─` once live worked duration is attached.
    let c1 = causa::runtime::new_block_id();
    let c2 = causa::runtime::new_block_id();
    let tools_ctx = Context::from_blocks(vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![thinking],
            },
            BlockMeta::from_source("assistant"),
        ),
        ContextBlock::new(
            c1,
            BlockContent::ToolCall(ToolCallPayload::new("read_file", json!({"path": "a.rs"}))),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c1,
                ToolResultStatus::Succeeded,
                ToolOutput::new(json!({"content": "1"})),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            c2,
            BlockContent::ToolCall(ToolCallPayload::new("read_file", json!({"path": "b.rs"}))),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::ToolResult(ToolResultPayload::new(
                c2,
                ToolResultStatus::Succeeded,
                ToolOutput::new(json!({"content": "2"})),
            )),
            BlockMeta::default(),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::Message {
                role: Role::Assistant,
                parts: vec![ContentPart::Text(TextPayload::new("done"))],
            },
            BlockMeta::from_source("assistant"),
        ),
    ])
    .unwrap();
    let tools_tr = Arc::new(Transcript::from_materials(&tools_ctx, &[]));
    let cold_rows = Rows::wrap(tools_tr.clone(), 80, &theme);
    let cold_text: Vec<String> = (0..cold_rows.len())
        .map(|i| cold_rows.row_text(i).unwrap())
        .collect();
    assert!(
        cold_text.iter().any(|l| l == "  ◆ Explored 2 files"),
        "{cold_text:?}"
    );
    assert!(
        !cold_text.iter().any(|l| l.contains("Worked for ")),
        "{cold_text:?}"
    );

    let mut state = ThinkingState::default();
    state.record_worked_duration(c1, std::time::Duration::from_millis(3700));
    let timed_rows = Rows::wrap_with_thinking(tools_tr, 80, &theme, &state);
    let timed_text: Vec<String> = (0..timed_rows.len())
        .map(|i| timed_rows.row_text(i).unwrap())
        .collect();
    assert!(
        timed_text.iter().any(|l| l == "─ Worked for 3.7s ─"),
        "{timed_text:?}"
    );
}
