use super::helpers::{
    collect_assistant_replies_from_blocks, collect_assistant_replies_from_transcript,
    is_assistant_role_header,
};

#[test]
fn export_warning_names_the_import_boundary() {
    assert_eq!(super::export_warning(true), "");
    let warning = super::export_warning(false);
    assert!(warning.contains("64 MiB"));
    assert!(warning.contains("cannot import"));
}

#[test]
fn collect_assistant_replies_skips_system_reminders_in_blocks_and_transcript() {
    use causa::kernel::{BlockContent, BlockMeta, ContextBlock, Role};

    let blocks = vec![
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(
                Role::User,
                "<system-reminder>\n[permission-mode]\nMode changed.\n</system-reminder>",
            ),
            BlockMeta::from_source(tars_kernel::sources::SYSTEM_REMINDER_SOURCE),
        ),
        // Even a hypothetical assistant-role block tagged as system-reminder is skipped.
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::Assistant, "synthetic reminder body"),
            BlockMeta::from_source("tars:system-reminder:lsp"),
        ),
        ContextBlock::new(
            causa::runtime::new_block_id(),
            BlockContent::text(Role::Assistant, "Real assistant reply"),
            BlockMeta::from_source("assistant"),
        ),
    ];

    assert_eq!(
        collect_assistant_replies_from_blocks(&blocks),
        vec!["Real assistant reply".to_owned()]
    );

    let expanded =
        crate::transcript::Transcript::from_history_blocks(&[blocks[0].clone(), blocks[2].clone()]);
    assert_eq!(
        collect_assistant_replies_from_transcript(&expanded),
        vec!["Real assistant reply".to_owned()]
    );
    assert!(!is_assistant_role_header(
        "● System reminder · tars:system-reminder"
    ));
}
