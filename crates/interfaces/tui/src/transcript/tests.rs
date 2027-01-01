use super::{Rows, Transcript, TranscriptSegment};
use causa::kernel::{BlockContent, Context, ContextBlock, Role};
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
fn mm08_transcript_and_history_view_render_media_badges_and_sanitize_controls() {
    use crate::app::history::HistoryView;
    use causa::kernel::{
        BlockMeta, ContentPart, MediaRef, TextPayload, ToolCallPayload, ToolOutput,
        ToolResultPayload, ToolResultStatus,
    };
    use std::collections::HashSet;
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
fn cc04_write_file_untrusted_action_sanitizes_all_rendered_spans() {
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };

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
    use causa::kernel::{
        BlockMeta, ToolCallPayload, ToolOutput, ToolResultPayload, ToolResultStatus,
    };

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
