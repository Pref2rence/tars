use base64::Engine as _;
use causa::kernel::{
    ArtifactHint, ArtifactKind, ArtifactStore, BlockContent, BlockMeta, ContentPart, Context,
    ContextBlock, MediaRef, Role, ToolOutput, ToolResultPayload, ToolResultStatus,
};
use causa::providers::{MediaResolver, MediaSource};
use causa::runtime::new_block_id;
use std::io::Write as _;
use std::sync::Arc;
use tars_context::media::*;
use tars_kernel::definition::{CredentialRef, Provider, SessionDefinition};
use tars_store_sqlite::StoredSessionSnapshot;
use tars_store_sqlite::history::{HistoryRecordEntry, HistoryStore};

fn minimal_png() -> Vec<u8> {
    let mut bytes = Vec::from(*b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R']);
    bytes.extend_from_slice(&[0x00; 17]);
    bytes
}

fn minimal_jpeg() -> Vec<u8> {
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00,
    ]
}

fn minimal_webp() -> Vec<u8> {
    let mut bytes = Vec::from(*b"RIFF");
    bytes.extend_from_slice(&12u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBP");
    bytes.extend_from_slice(b"VP8 ");
    bytes.extend_from_slice(&[0u8; 8]);
    bytes
}

fn test_definition() -> SessionDefinition {
    SessionDefinition {
        provider: Provider::Anthropic,
        model: "claude-sonnet-4-5".into(),
        endpoint: None,
        credential: CredentialRef::Environment("TARS_UNUSED_TEST_KEY".into()),
        work_timeout_secs: None,
        retained_work_capacity: 8,
        max_model_rounds: Some(1),
        max_tool_calls: Some(0),
        max_output_tokens: Some(1024),
        reasoning_effort: None,
        enabled_reasoning_efforts: None,
        input_modalities: None,
        temperature: None,
        extra_body: Default::default(),
        extra_tools: Default::default(),
        web_search: None,
        max_model_attempts: None,
        render_options: Default::default(),
        workspace_root: None,
        tools: Vec::new(),
        tool_limits: Default::default(),
        write_limits: None,
        permission_mode: None,
        command: None,
        mcp_servers: Vec::new(),
        context_window: None,
        auto_compact: true,
        compact_threshold: 70,
        prompt_cache: true,
        prelude: Default::default(),
        code_execution: None,
        tool_search: Default::default(),
    }
}

#[tokio::test]
async fn mm01_vault_resolves_managed_and_mcp_artifact_references() {
    let dir = tempfile::tempdir().unwrap();
    let session_id = uuid::Uuid::now_v7().to_string();
    let store = Arc::new(HistoryStore::new(dir.path(), &session_id, vec![]));
    let artifacts = tars_context::compact::artifacts::HistoryArtifacts::new(
        store.clone() as Arc<dyn tars_context::ports::CompactionHistoryStore>
    );

    let png_bytes = minimal_png();
    let artifact_ref = artifacts
        .persist(
            &png_bytes,
            ArtifactHint::new("mcp_tool", new_block_id(), ArtifactKind::FullOutput),
        )
        .await
        .unwrap();

    let vault = MediaVault::new();
    vault.bind_history_store(store.clone());
    let resolver = crate::assembly::MediaVaultResolver::new(vault.clone());
    let prepared = prepare_image_from_bytes(minimal_jpeg(), Some("cam.jpg")).unwrap();
    vault.insert_batch(std::slice::from_ref(&prepared)).unwrap();

    // Resolve media:sha256:*
    let resolved_user = resolver.resolve(&prepared.media_ref()).expect("user image");
    assert_eq!(resolved_user.media_type, "image/jpeg");
    let MediaSource::Inline { data_base64 } = resolved_user.source else {
        panic!("expected inline payload");
    };
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&data_base64)
            .unwrap(),
        prepared.bytes.as_ref()
    );

    // Mismatched MIME on managed ref returns None.
    let wrong_mime = MediaRef::new("image/png", &prepared.reference);
    assert!(resolver.resolve(&wrong_mime).is_none());

    // Resolve MCP artifact:<uuid>
    let mcp_media_ref = MediaRef::new("image/png", &artifact_ref.id);
    let resolved_mcp = resolver
        .resolve(&mcp_media_ref)
        .expect("mcp artifact image");
    assert_eq!(resolved_mcp.media_type, "image/png");
    let MediaSource::Inline {
        data_base64: mcp_b64,
    } = resolved_mcp.source
    else {
        panic!("expected inline MCP payload");
    };
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&mcp_b64)
            .unwrap(),
        png_bytes
    );

    // Non-media MIME or missing artifact returns None.
    assert!(
        resolver
            .resolve(&MediaRef::new("text/plain", &artifact_ref.id))
            .is_none()
    );
    let missing_artifact = format!("artifact:{}", uuid::Uuid::now_v7());
    assert!(
        resolver
            .resolve(&MediaRef::new("image/png", &missing_artifact))
            .is_none()
    );

    // Oversized artifact (> MAX_IMAGE_BYTES) fails bounded check and returns None.
    let oversized_ref = artifacts
        .persist(
            &vec![0x11u8; MAX_IMAGE_BYTES + 1],
            ArtifactHint::new("mcp_tool", new_block_id(), ArtifactKind::FullOutput),
        )
        .await
        .unwrap();
    assert!(
        resolver
            .resolve(&MediaRef::new("image/png", &oversized_ref.id))
            .is_none()
    );
}

#[test]
fn mm02_managed_reference_validator_and_record_validation_counterexamples() {
    let prepared = prepare_image_from_bytes(minimal_png(), Some("ok.png")).unwrap();
    assert!(validate_managed_media_ref(&prepared.media_ref()).is_ok());

    let valid_artifact_img =
        MediaRef::new("image/webp", format!("artifact:{}", uuid::Uuid::now_v7()));
    assert!(validate_managed_media_ref(&valid_artifact_img).is_ok());

    let valid_artifact_pdf = MediaRef::new(
        "application/pdf",
        format!("artifact:{}", uuid::Uuid::now_v7()),
    );
    assert!(validate_managed_media_ref(&valid_artifact_pdf).is_ok());

    // Counterexamples rejected by validate_managed_media_ref:
    let bad_refs = vec![
        MediaRef::new("image/png", "https://example.com/a.png"),
        MediaRef::new("image/png", "/tmp/a.png"),
        MediaRef::new("image/png", "file:///tmp/a.png"),
        MediaRef::new("image/png", "data:image/png;base64,iVBOR"),
        MediaRef::new("image/png", "unknown:1234"),
        MediaRef::new("image/png", format!("media:sha256:{}", "A".repeat(64))),
        MediaRef::new("image/png", "media:sha256:deadbeef"),
        MediaRef::new("image/svg+xml", &prepared.reference),
        MediaRef::new("application/pdf", &prepared.reference),
        MediaRef::new("image/png", "artifact:not-a-uuid"),
        MediaRef::new("text/plain", format!("artifact:{}", uuid::Uuid::now_v7())),
    ];
    for bad in &bad_refs {
        assert!(
            validate_managed_media_ref(bad).is_err(),
            "expected rejection for {bad:?}"
        );
    }

    // StoredSessionSnapshot::validate accepts valid media refs and rejects counterexamples.
    let session_id = uuid::Uuid::now_v7().to_string();
    let valid_context = Context::from_blocks(vec![
        multimodal_input(Some("look"), &[prepared.media_ref()]).unwrap(),
        ContextBlock::new(
            new_block_id(),
            BlockContent::ToolResult(
                ToolResultPayload::new(
                    new_block_id(),
                    ToolResultStatus::Succeeded,
                    ToolOutput::new(serde_json::json!({"ok": true})),
                )
                .with_media(vec![valid_artifact_img]),
            ),
            BlockMeta::default(),
        ),
    ])
    .unwrap();
    let valid_record = StoredSessionSnapshot::new_with_compaction(
        session_id.clone(),
        uuid::Uuid::now_v7().to_string(),
        None,
        test_definition(),
        valid_context,
        None,
        None,
        None,
        Vec::<HistoryRecordEntry>::new(),
        None,
        None,
        1_700_000_000_000,
    )
    .unwrap();
    assert!(valid_record.validate(&session_id).is_ok());

    for bad in bad_refs {
        let bad_ctx = Context::from_blocks(vec![ContextBlock::new(
            new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Media(bad.clone())],
            },
            BlockMeta::from_source("user"),
        )])
        .unwrap();
        let bad_record_res = StoredSessionSnapshot::new_with_compaction(
            session_id.clone(),
            uuid::Uuid::now_v7().to_string(),
            None,
            test_definition(),
            bad_ctx.clone(),
            None,
            None,
            None,
            Vec::new(),
            None,
            None,
            1_700_000_000_000,
        );
        assert!(
            bad_record_res.is_err(),
            "expected StoredSessionSnapshot::new_with_compaction to reject {bad:?}"
        );
        let mut raw_record = valid_record.clone();
        raw_record.context = bad_ctx;
        assert!(
            raw_record.validate(&session_id).is_err(),
            "expected StoredSessionSnapshot::validate to reject {bad:?}"
        );
    }

    // Verify verify_managed_blob catches tampered bytes and empty/corrupt blobs.
    let mut tampered = prepared.bytes.to_vec();
    let last = tampered.last_mut().unwrap();
    *last ^= 0xFF;
    assert!(matches!(
        verify_managed_blob(&prepared.reference, &tampered),
        Err(MediaError::CorruptMedia { .. })
    ));

    // Also test prepared_image_from_path reading exact boundary via Write + File.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("written.webp");
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(&minimal_webp()).unwrap();
    f.flush().unwrap();
    assert_eq!(
        prepare_image_from_path(&path).unwrap().media_type,
        "image/webp"
    );
}

#[test]
fn archived_images_reserve_quota_without_resident_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Arc::new(tars_store_sqlite::SqliteMediaBlobRepository::new(
        dir.path(),
        "session",
        "agent",
    ));
    let vault = MediaVault::new();
    let mut remaining = MAX_SESSION_MEDIA_BYTES;
    while remaining > 0 {
        let key = format!("media:sha256:{remaining:064x}");
        let size = remaining.min(MAX_IMAGE_BYTES);
        vault.register_archived(&key, size, repo.clone()).unwrap();
        vault.register_archived(&key, size, repo.clone()).unwrap();
        remaining -= size;
    }
    assert_eq!(vault.total_bytes(), 0);
    assert!(vault.is_empty());
    let image = prepare_image_from_bytes(minimal_png(), None).unwrap();
    assert!(matches!(
        vault.insert_one(&image),
        Err(MediaError::SessionQuotaExceeded { .. })
    ));
}
