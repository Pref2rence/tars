use super::*;
use causa::kernel::{BlockContent, MediaRef};
use std::io::Write as _;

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

fn minimal_gif87a() -> Vec<u8> {
    b"GIF87a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00,".to_vec()
}

fn minimal_gif89a() -> Vec<u8> {
    b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00,".to_vec()
}

fn minimal_webp() -> Vec<u8> {
    let mut bytes = Vec::from(*b"RIFF");
    bytes.extend_from_slice(&12u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBP");
    bytes.extend_from_slice(b"VP8 ");
    bytes.extend_from_slice(&[0u8; 8]);
    bytes
}

fn png_of_exact_size(len: usize, seed: u8) -> Vec<u8> {
    assert!(len >= 8);
    let mut bytes = vec![seed; len];
    bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes
}

#[test]
fn mm01_constants_match_contract() {
    assert_eq!(MAX_IMAGE_BYTES, 5_242_880);
    assert_eq!(MAX_IMAGES_PER_MESSAGE, 8);
    assert_eq!(MAX_SESSION_MEDIA_BYTES, 64 * 1024 * 1024);
    assert_eq!(GATEWAY_INLINE_IMAGE_LIMIT_BYTES, 5_242_883);
}

#[test]
fn mm01_magic_byte_detection_and_spoofed_extension_rejection() {
    assert_eq!(detect_image_mime(&minimal_png()), Some("image/png"));
    assert_eq!(detect_image_mime(&minimal_jpeg()), Some("image/jpeg"));
    assert_eq!(detect_image_mime(&minimal_gif87a()), Some("image/gif"));
    assert_eq!(detect_image_mime(&minimal_gif89a()), Some("image/gif"));
    assert_eq!(detect_image_mime(&minimal_webp()), Some("image/webp"));

    assert_eq!(
        detect_image_mime(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
        None
    );
    assert_eq!(detect_image_mime(b"not an image"), None);
    assert_eq!(detect_image_mime(b"RIFF1234WEBQ"), None);
    assert_eq!(detect_image_mime(b"RIFF1234WEB"), None);
    assert_eq!(detect_image_mime(b""), None);

    let dir = tempfile::tempdir().unwrap();
    let spoofed_jpeg_path = dir.path().join("photo.png");
    std::fs::write(&spoofed_jpeg_path, minimal_jpeg()).unwrap();
    let prepared = prepare_image_from_path(&spoofed_jpeg_path).unwrap();
    assert_eq!(prepared.media_type, "image/jpeg");
    assert!(is_managed_media_ref(&prepared.reference));

    let spoofed_text_path = dir.path().join("evil.png");
    std::fs::write(&spoofed_text_path, b"hello world").unwrap();
    assert!(matches!(
        prepare_image_from_path(&spoofed_text_path),
        Err(MediaError::UnsupportedFormat)
    ));

    let svg_path = dir.path().join("vector.svg");
    std::fs::write(&svg_path, b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
    assert!(matches!(
        prepare_image_from_path(&svg_path),
        Err(MediaError::UnsupportedFormat)
    ));

    let empty_path = dir.path().join("empty.png");
    std::fs::write(&empty_path, b"").unwrap();
    assert!(matches!(
        prepare_image_from_path(&empty_path),
        Err(MediaError::EmptyFile)
    ));

    assert!(matches!(
        prepare_image_from_path(dir.path()),
        Err(MediaError::NotRegularFile { .. })
    ));
}

#[cfg(unix)]
#[test]
fn mm01_rejects_non_regular_fifo_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo_path = dir.path().join("pipe.png");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("mkfifo should exist on unix");
    assert!(status.success());

    let err = prepare_image_from_path(&fifo_path).unwrap_err();
    assert!(matches!(err, MediaError::NotRegularFile { .. }));
}

#[test]
fn mm01_exact_5mib_accepted_and_5mib_plus_1_rejected() {
    let dir = tempfile::tempdir().unwrap();

    let exact_bytes = png_of_exact_size(MAX_IMAGE_BYTES, 0x42);
    let exact_path = dir.path().join("exact.png");
    std::fs::write(&exact_path, &exact_bytes).unwrap();
    let prepared = prepare_image_from_path(&exact_path).unwrap();
    assert_eq!(prepared.size_bytes, MAX_IMAGE_BYTES);
    assert_eq!(prepared.bytes.len(), MAX_IMAGE_BYTES);
    assert_eq!(prepared.media_type, "image/png");

    let over_bytes = png_of_exact_size(MAX_IMAGE_BYTES + 1, 0x42);
    let over_path = dir.path().join("over.png");
    std::fs::write(&over_path, &over_bytes).unwrap();
    assert!(matches!(
        prepare_image_from_path(&over_path),
        Err(MediaError::FileTooLarge {
            size_bytes: 5_242_881,
            max_bytes: 5_242_880,
        })
    ));
    assert!(matches!(
        prepare_image_from_bytes(over_bytes, Some("over.png")),
        Err(MediaError::FileTooLarge {
            size_bytes: 5_242_881,
            max_bytes: 5_242_880,
        })
    ));
}

#[test]
fn mm01_name_sanitization_and_multimodal_input_variants() {
    let prepared =
        prepare_image_from_bytes(minimal_png(), Some("/secret/host/\x1b[31mshot\n.png")).unwrap();
    assert_eq!(prepared.name.as_deref(), Some("[31mshot.png"));

    let media_ref = prepared.media_ref();
    let both = multimodal_input(Some("describe this"), std::slice::from_ref(&media_ref)).unwrap();
    assert!(matches!(
        both.content(),
        BlockContent::Message { parts, .. } if parts.len() == 2
    ));

    let img_only = multimodal_input(None, std::slice::from_ref(&media_ref)).unwrap();
    assert!(matches!(
        img_only.content(),
        BlockContent::Message { parts, .. } if parts.len() == 1
    ));
    let img_empty_text = multimodal_input(Some(""), std::slice::from_ref(&media_ref)).unwrap();
    assert!(matches!(
        img_empty_text.content(),
        BlockContent::Message { parts, .. } if parts.len() == 1
    ));

    assert!(matches!(
        multimodal_input(None, &[]),
        Err(MediaError::EmptyInput)
    ));
    assert!(matches!(
        multimodal_input(Some(""), &[]),
        Err(MediaError::EmptyInput)
    ));

    let nine_refs = vec![media_ref.clone(); MAX_IMAGES_PER_MESSAGE + 1];
    assert!(matches!(
        multimodal_input(Some("too many"), &nine_refs),
        Err(MediaError::TooManyImages {
            count: 9,
            max_images: 8
        })
    ));

    let eight_refs = vec![media_ref; MAX_IMAGES_PER_MESSAGE];
    assert!(multimodal_input(None, &eight_refs).is_ok());

    let external = MediaRef::new("image/png", "https://example.com/a.png");
    assert!(matches!(
        multimodal_input(Some("bad"), &[external]),
        Err(MediaError::InvalidReference { .. })
    ));
}

#[test]
fn mm01_vault_dedup_quota_and_rollback() {
    let vault = MediaVault::new();
    let img_a =
        prepare_image_from_bytes(png_of_exact_size(4 * 1024 * 1024, 1), Some("a.png")).unwrap();
    let img_b =
        prepare_image_from_bytes(png_of_exact_size(4 * 1024 * 1024, 2), Some("b.png")).unwrap();

    let (refs, added) = vault
        .insert_batch_with_added(&[img_a.clone(), img_a.clone()])
        .unwrap();
    assert_eq!(refs.len(), 2);
    assert_eq!(added.len(), 1);
    assert_eq!(vault.len(), 1);
    assert_eq!(vault.total_bytes(), 4 * 1024 * 1024);

    let (_, added2) = vault
        .insert_batch_with_added(&[img_a.clone(), img_b.clone()])
        .unwrap();
    assert_eq!(added2, vec![img_b.reference.clone()]);
    assert_eq!(vault.total_bytes(), 8 * 1024 * 1024);

    vault.remove_keys(&added2);
    assert!(vault.contains(&img_a.reference));
    assert!(!vault.contains(&img_b.reference));
    assert_eq!(vault.len(), 1);
    assert_eq!(vault.total_bytes(), 4 * 1024 * 1024);

    let quota_vault = MediaVault::new();
    for i in 0..12u8 {
        let five_mib =
            prepare_image_from_bytes(png_of_exact_size(MAX_IMAGE_BYTES, i + 10), None).unwrap();
        quota_vault.insert_batch(&[five_mib]).unwrap();
    }
    let four_mib = prepare_image_from_bytes(png_of_exact_size(4 * 1024 * 1024, 99), None).unwrap();
    quota_vault
        .insert_batch(std::slice::from_ref(&four_mib))
        .unwrap();
    assert_eq!(quota_vault.total_bytes(), MAX_SESSION_MEDIA_BYTES);

    quota_vault
        .insert_batch(std::slice::from_ref(&four_mib))
        .unwrap();

    let extra = prepare_image_from_bytes(minimal_png(), Some("extra.png")).unwrap();
    let err = quota_vault
        .insert_batch(std::slice::from_ref(&extra))
        .unwrap_err();
    assert!(matches!(
        err,
        MediaError::SessionQuotaExceeded {
            current_bytes,
            additional_bytes,
            max_bytes,
        } if current_bytes == MAX_SESSION_MEDIA_BYTES
            && additional_bytes == extra.size_bytes
            && max_bytes == MAX_SESSION_MEDIA_BYTES
    ));
    assert!(!quota_vault.contains(&extra.reference));
    assert_eq!(quota_vault.total_bytes(), MAX_SESSION_MEDIA_BYTES);
}

#[test]
fn mm02_managed_reference_validator_and_blob_integrity_checks() {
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

    let mut tampered = prepared.bytes.to_vec();
    let last = tampered.last_mut().unwrap();
    *last ^= 0xFF;
    assert!(matches!(
        verify_managed_blob(&prepared.reference, &tampered),
        Err(MediaError::CorruptMedia { .. })
    ));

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
fn shared_media_vault_isolates_per_agent_artifact_archives_and_dedups_managed_blobs() {
    use crate::ports::{ArtifactArchiveReader, ContextStoreError};
    use base64::Engine as _;
    use causa::kernel::{BlockId, ContextBlock};
    use std::collections::HashMap;
    use std::ops::Range;
    use std::sync::Arc;
    use tars_kernel::history::{HistoryRecord, HistoryRecordEntry};

    struct StubArchive {
        artifacts: HashMap<String, Vec<u8>>,
    }

    impl ArtifactArchiveReader for StubArchive {
        fn entries(&self) -> Vec<HistoryRecordEntry> {
            Vec::new()
        }
        fn has_record(&self, _: &str) -> bool {
            false
        }
        fn read_record(&self, id: &str) -> Result<HistoryRecord, ContextStoreError> {
            Err(ContextStoreError::NotFound(id.to_owned()))
        }
        fn read_original_block(
            &self,
            id: &str,
            _: BlockId,
        ) -> Result<ContextBlock, ContextStoreError> {
            Err(ContextStoreError::NotFound(id.to_owned()))
        }
        fn read_original_block_text(
            &self,
            id: &str,
            _: BlockId,
        ) -> Result<String, ContextStoreError> {
            Err(ContextStoreError::NotFound(id.to_owned()))
        }
        fn verify_artifact_reference(&self, id: &str, _: BlockId) -> Result<(), ContextStoreError> {
            Err(ContextStoreError::NotFound(id.to_owned()))
        }
        fn read_spilled_artifact(
            &self,
            id: &str,
            _: Option<Range<u64>>,
        ) -> Result<Vec<u8>, ContextStoreError> {
            Err(ContextStoreError::NotFound(id.to_owned()))
        }
        fn read_artifact_bytes(
            &self,
            id: &str,
            _: usize,
        ) -> Result<Option<Vec<u8>>, ContextStoreError> {
            Ok(self.artifacts.get(id).cloned())
        }
        fn verify_spilled_artifact(&self, id: &str) -> Result<(), ContextStoreError> {
            if self.artifacts.contains_key(id) {
                Ok(())
            } else {
                Err(ContextStoreError::NotFound(id.to_owned()))
            }
        }
        fn read_count(&self) -> usize {
            0
        }
        fn artifact_read_count(&self) -> usize {
            0
        }
    }

    let vault = MediaVault::new();
    let shared_png = prepare_image_from_bytes(minimal_png(), Some("shared.png")).unwrap();
    vault
        .insert_batch(std::slice::from_ref(&shared_png))
        .unwrap();
    // Re-inserting the same content-addressed image from a second agent does not double-charge quota.
    vault
        .insert_batch(std::slice::from_ref(&shared_png))
        .unwrap();
    assert_eq!(vault.len(), 1);
    assert_eq!(vault.total_bytes(), shared_png.size_bytes);

    let root_id = uuid::Uuid::now_v7().to_string();
    let child_id = uuid::Uuid::now_v7().to_string();
    let root_archive: Arc<dyn ArtifactArchiveReader> = Arc::new(StubArchive {
        artifacts: HashMap::from([(root_id.clone(), minimal_png())]),
    });
    let child_archive: Arc<dyn ArtifactArchiveReader> = Arc::new(StubArchive {
        artifacts: HashMap::from([(child_id.clone(), minimal_jpeg())]),
    });
    vault.bind_history_store(root_archive.clone());

    let root_ref = format!("artifact:{root_id}");
    let child_ref = format!("artifact:{child_id}");

    // Default resolve_inline sees root's bound archive only.
    assert!(vault.resolve_inline(&root_ref, "image/png").is_some());
    assert!(vault.resolve_inline(&child_ref, "image/jpeg").is_none());

    // Explicit per-agent archive scopes artifact:<uuid> strictly to that agent while still serving shared media:sha256:*.
    let (_, child_b64) = vault
        .resolve_inline_with_archive(&child_ref, "image/jpeg", Some(child_archive.as_ref()))
        .expect("child artifact resolves with child archive");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&child_b64)
            .unwrap(),
        minimal_jpeg()
    );
    assert!(
        vault
            .resolve_inline_with_archive(&root_ref, "image/png", Some(child_archive.as_ref()))
            .is_none(),
        "child archive must not read root-only spilled artifact"
    );
    assert!(
        vault
            .resolve_inline_with_archive(
                &shared_png.reference,
                shared_png.media_type,
                Some(child_archive.as_ref())
            )
            .is_some(),
        "shared managed media remains accessible to child agent"
    );
}
