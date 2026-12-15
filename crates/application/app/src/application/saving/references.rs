use std::sync::Arc;
use tars_store_sqlite::StoredSessionSnapshot;

pub(super) fn prepare_references(
    record: &StoredSessionSnapshot,
    history: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: &tars_context::media::MediaVault,
) -> Result<Vec<tars_context::media::ManagedMediaBlob>, tars_store_sqlite::StoreError> {
    check_artifact_references(record, history, Some(media_vault))?;
    let media_refs = tars_context::media::collect_context_managed_media_refs(&record.context);
    media_vault
        .snapshot_blobs_for_refs(&media_refs)
        .map_err(|err| {
            let block_id = first_block_for_media_refs(&record.context, &media_refs);
            tars_store_sqlite::StoreError::References(Arc::new(
                crate::material::MaterialError::ReferenceUnavailable {
                    block_id,
                    source: std::io::Error::new(std::io::ErrorKind::NotFound, err.to_string()),
                },
            ))
        })
}

/// Deep check of the snapshot's history, spilled artifact, and media references before
/// it is written: history references must name a record in the snapshot's own
/// index whose file still exists and holds that original block; spilled artifact
/// references (`artifact:<id>`) must exist and be readable in SQLite `artifacts`;
/// managed `media:sha256:<64hex>` references must be present in `media_vault`.
/// Runs on the blocking pool.
fn check_artifact_references(
    record: &StoredSessionSnapshot,
    history: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
) -> Result<(), tars_store_sqlite::StoreError> {
    check_blocks_artifact_references(
        record.context.blocks(),
        &record.history,
        history,
        media_vault,
    )
}

pub(in crate::application) fn check_blocks_artifact_references(
    blocks: &[causa::kernel::ContextBlock],
    history_index: &[tars_context::compact::HistoryRecordEntry],
    history: Option<&dyn tars_context::ports::ArtifactArchiveReader>,
    media_vault: Option<&tars_context::media::MediaVault>,
) -> Result<(), tars_store_sqlite::StoreError> {
    let check_media = |block_id: causa::kernel::BlockId,
                       media: &causa::kernel::MediaRef|
     -> Result<(), tars_store_sqlite::StoreError> {
        let refused = |source: std::io::Error| {
            tars_store_sqlite::StoreError::References(Arc::new(
                crate::material::MaterialError::ReferenceUnavailable { block_id, source },
            ))
        };
        tars_context::media::validate_managed_media_ref(media).map_err(|err| {
            refused(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                err.to_string(),
            ))
        })?;
        if tars_context::media::is_managed_media_ref(&media.reference) {
            if let Some(vault) = media_vault
                && !vault.contains(&media.reference)
            {
                return Err(refused(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("missing managed media blob {}", media.reference),
                )));
            }
            return Ok(());
        }
        if let Ok(artifact_id) = tars_kernel::ids::parse_spilled_artifact_id(&media.reference) {
            let history = history.ok_or_else(|| {
                refused(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "media artifact reference {}: this session keeps no artifact store",
                        media.reference
                    ),
                ))
            })?;
            history
                .verify_spilled_artifact(artifact_id)
                .map_err(|error| match error {
                    tars_context::ports::ContextStoreError::NotFound(msg) => {
                        refused(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("media artifact reference {}: {msg}", media.reference),
                        ))
                    }
                    tars_context::ports::ContextStoreError::Io(kind) => {
                        refused(std::io::Error::other(format!(
                            "media artifact reference {}: {kind}",
                            media.reference
                        )))
                    }
                    other => refused(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("media artifact reference {}: {other}", media.reference),
                    )),
                })?;
        }
        Ok(())
    };

    for block in blocks {
        match block.content() {
            causa::kernel::BlockContent::Message { parts, .. } => {
                for part in parts {
                    if let causa::kernel::ContentPart::Media(media) = part {
                        check_media(block.id(), media)?;
                    }
                }
            }
            causa::kernel::BlockContent::ToolResult(result) => {
                for media in &result.media {
                    check_media(block.id(), media)?;
                }
                let Some(artifact) = &result.output.artifact else {
                    continue;
                };
                let refused = |source: std::io::Error| {
                    tars_store_sqlite::StoreError::References(Arc::new(
                        crate::material::MaterialError::ReferenceUnavailable {
                            block_id: block.id(),
                            source,
                        },
                    ))
                };
                let invalid = |reason: String| {
                    refused(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("history artifact reference {}: {reason}", artifact.id),
                    ))
                };
                if artifact
                    .id
                    .starts_with(tars_kernel::ids::ARTIFACT_ID_PREFIX)
                {
                    let artifact_id = tars_kernel::ids::parse_spilled_artifact_id(&artifact.id)
                        .map_err(|reason| invalid(reason.into()))?;
                    let history = history.ok_or_else(|| {
                        invalid("this session keeps no artifact directory".into())
                    })?;
                    history
                        .verify_spilled_artifact(artifact_id)
                        .map_err(|error| match error {
                            tars_context::ports::ContextStoreError::NotFound(msg) => {
                                refused(std::io::Error::new(
                                    std::io::ErrorKind::NotFound,
                                    format!("artifact reference {}: {msg}", artifact.id),
                                ))
                            }
                            tars_context::ports::ContextStoreError::Io(kind) => {
                                refused(std::io::Error::other(format!(
                                    "artifact reference {}: {kind}",
                                    artifact.id
                                )))
                            }
                            other => invalid(other.to_string()),
                        })?;
                    continue;
                }
                let (record_id, block_id) = tars_kernel::ids::parse_artifact_id(&artifact.id)
                    .map_err(|reason| invalid(reason.into()))?;
                if !history_index
                    .iter()
                    .any(|entry| entry.record_id == record_id)
                {
                    return Err(invalid(
                        "the record is not in this session's history index".into(),
                    ));
                }
                let history = history
                    .ok_or_else(|| invalid("this session keeps no history records".into()))?;
                history
                    .verify_artifact_reference(record_id, block_id)
                    .map_err(|error| match error {
                        tars_context::ports::ContextStoreError::NotFound(msg) => {
                            refused(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                format!("history artifact reference {}: {msg}", artifact.id),
                            ))
                        }
                        tars_context::ports::ContextStoreError::Io(kind) => {
                            refused(std::io::Error::other(format!(
                                "history artifact reference {}: {kind}",
                                artifact.id
                            )))
                        }
                        other => invalid(other.to_string()),
                    })?;
            }
            causa::kernel::BlockContent::ToolCall(_)
            | causa::kernel::BlockContent::ToolChange(_) => {}
        }
    }
    Ok(())
}

fn first_block_for_media_refs(
    context: &causa::kernel::Context,
    refs: &std::collections::BTreeSet<String>,
) -> causa::kernel::BlockId {
    for block in context.blocks() {
        match block.content() {
            causa::kernel::BlockContent::Message { parts, .. } => {
                if parts.iter().any(|part| {
                    matches!(part, causa::kernel::ContentPart::Media(m) if refs.contains(&m.reference))
                }) {
                    return block.id();
                }
            }
            causa::kernel::BlockContent::ToolResult(result) => {
                if result.media.iter().any(|m| refs.contains(&m.reference)) {
                    return block.id();
                }
            }
            causa::kernel::BlockContent::ToolCall(_) | causa::kernel::BlockContent::ToolChange(_) => {}
        }
    }
    causa::kernel::BlockId::new(uuid::Uuid::nil())
}
