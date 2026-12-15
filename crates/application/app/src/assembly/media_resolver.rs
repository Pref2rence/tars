//! Adapter bridging [`tars_context::media::MediaVault`] to Causa's [`causa::providers::MediaResolver`].

use std::sync::Arc;
use tars_context::media::MediaVault;
use tars_context::ports::ArtifactArchiveReader;

/// Adapter bridging [`MediaVault::resolve_inline_with_archive`] to Causa's [`causa::providers::MediaResolver`].
#[derive(Clone)]
pub(crate) struct MediaVaultResolver {
    vault: MediaVault,
    archive: Option<Arc<dyn ArtifactArchiveReader>>,
}

impl MediaVaultResolver {
    #[cfg(test)]
    pub(crate) fn new(vault: MediaVault) -> Self {
        Self {
            vault,
            archive: None,
        }
    }

    pub(crate) fn with_archive(
        vault: MediaVault,
        archive: Option<Arc<dyn ArtifactArchiveReader>>,
    ) -> Self {
        Self { vault, archive }
    }
}

impl causa::providers::MediaResolver for MediaVaultResolver {
    fn resolve(&self, r: &causa::kernel::MediaRef) -> Option<causa::providers::MediaPayload> {
        let (media_type, data_base64) = self.vault.resolve_inline_with_archive(
            &r.reference,
            &r.media_type,
            self.archive.as_deref(),
        )?;
        Some(causa::providers::MediaPayload::inline(
            media_type,
            data_base64,
        ))
    }
}
