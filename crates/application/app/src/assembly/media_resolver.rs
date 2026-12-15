//! Adapter bridging [`tars_context::media::MediaVault`] to Causa's [`causa::providers::MediaResolver`].

use tars_context::media::MediaVault;

/// Adapter bridging [`MediaVault::resolve_inline`] to Causa's [`causa::providers::MediaResolver`].
#[derive(Clone)]
pub(crate) struct MediaVaultResolver(pub(crate) MediaVault);

impl causa::providers::MediaResolver for MediaVaultResolver {
    fn resolve(&self, r: &causa::kernel::MediaRef) -> Option<causa::providers::MediaPayload> {
        let (media_type, data_base64) = self.0.resolve_inline(&r.reference, &r.media_type)?;
        Some(causa::providers::MediaPayload::inline(
            media_type,
            data_base64,
        ))
    }
}
