//! Safe multimodal image ingestion, content-addressed media storage, and resolver wiring.

#[cfg(test)]
mod tests;

pub use tars_context::media::*;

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
