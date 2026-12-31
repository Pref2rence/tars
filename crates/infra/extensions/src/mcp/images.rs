//! Narrow write-only artifact sink for opted-in HTTP client results.
use causa::kernel::{ArtifactHint, ArtifactRef, ArtifactStore, StoreError};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct ImageSink<'a> {
    store: &'a dyn ArtifactStore,
    secrets: &'a [(String, String)],
    used: AtomicBool,
}

impl<'a> ImageSink<'a> {
    pub(super) fn new(store: &'a dyn ArtifactStore, secrets: &'a [(String, String)]) -> Self {
        Self {
            store,
            secrets,
            used: AtomicBool::new(false),
        }
    }
}

fn allowed(data: &[u8], secrets: &[(String, String)]) -> bool {
    data.len() <= tars_context::media::MAX_IMAGE_BYTES
        && tars_context::media::detect_image_mime(data) == Some("image/png")
        && !secrets.iter().any(|(_, value)| {
            !value.is_empty() && data.windows(value.len()).any(|w| w == value.as_bytes())
        })
}

#[async_trait::async_trait]
impl ArtifactStore for ImageSink<'_> {
    async fn persist(&self, data: &[u8], hint: ArtifactHint) -> Result<ArtifactRef, StoreError> {
        if self.used.swap(true, Ordering::Relaxed) || !allowed(data, self.secrets) {
            return Err(StoreError::Persist("Client image rejected".into()));
        }
        self.store.persist(data, hint).await
    }
    async fn read(&self, _: &str, _: Option<std::ops::Range<u64>>) -> Result<Vec<u8>, StoreError> {
        Err(StoreError::Read("Client image sink is write-only".into()))
    }
}

#[test]
fn client_png_blocks_header_echo_and_oversize_before_storage() {
    let secrets = vec![("authorization".to_owned(), "test-secret".to_owned())];
    let png = b"\x89PNG\r\n\x1a\n";
    assert!(allowed(png, &secrets));
    assert!(!allowed(b"not an image", &secrets));
    assert!(!allowed(
        &[png.as_slice(), b"test-secret"].concat(),
        &secrets
    ));
    let mut big = png.to_vec();
    big.resize(tars_context::media::MAX_IMAGE_BYTES + 1, 0);
    assert!(!allowed(&big, &secrets));
}
