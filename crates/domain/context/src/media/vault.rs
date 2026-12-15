use super::types::{
    MAX_IMAGE_BYTES, MAX_IMAGES_PER_MESSAGE, MAX_SESSION_MEDIA_BYTES, MediaError, PreparedImage,
    is_managed_media_ref, is_supported_artifact_media_mime, is_supported_image_mime,
    parse_managed_media_sha256, verify_managed_blob,
};
use crate::ports::ArtifactArchiveReader;
use base64::Engine as _;
use causa::kernel::MediaRef;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};
use tars_kernel::ids::parse_spilled_artifact_id;

/// Content-addressed media reference paired with its verified raw image bytes.
pub type ManagedMediaBlob = (String, Arc<[u8]>);

struct MediaEntry {
    media_type: &'static str,
    bytes: Arc<[u8]>,
    base64: OnceLock<String>,
}

/// Already-verified archive handle for a reference whose bytes are not resident yet.
struct ArchivedEntry {
    size: usize,
    repo: Arc<dyn crate::ports::MediaBlobRepository>,
}

#[derive(Default)]
struct VaultState {
    entries: HashMap<String, Arc<MediaEntry>>,
    archived: HashMap<String, ArchivedEntry>,
    total_bytes: usize,
    archived_bytes: usize,
}

impl VaultState {
    /// Deduplicated bytes charged to the session quota: resident media plus registered archives.
    fn committed_bytes(&self) -> usize {
        self.total_bytes.saturating_add(self.archived_bytes)
    }
}

/// Build the quota failure for `current_bytes` plus `additional_bytes`.
fn quota_exceeded(current_bytes: usize, additional_bytes: usize) -> MediaError {
    MediaError::SessionQuotaExceeded {
        current_bytes,
        additional_bytes,
        max_bytes: MAX_SESSION_MEDIA_BYTES,
    }
}

struct VaultInner {
    state: RwLock<VaultState>,
    history_store: RwLock<Option<Arc<dyn ArtifactArchiveReader>>>,
}

/// Thread-safe, cloneable in-memory media vault backing one session instance.
///
/// Serves both user-submitted `media:sha256:<64hex>` images from memory and
/// MCP-produced `artifact:<uuid>` media lazily from the bound history store.
/// Managed images may also be registered as verified archives only; their bytes
/// count against the session quota immediately and are loaded on first use.
#[derive(Clone)]
pub struct MediaVault {
    inner: Arc<VaultInner>,
}

impl Default for MediaVault {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MediaVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (count, total_bytes) = match self.inner.state.read() {
            Ok(state) => (state.entries.len(), state.total_bytes),
            Err(_) => (0, 0),
        };
        f.debug_struct("MediaVault")
            .field("entries", &count)
            .field("total_bytes", &total_bytes)
            .finish_non_exhaustive()
    }
}

impl MediaVault {
    /// Construct an empty media vault with no bound history store.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(VaultInner {
                state: RwLock::new(VaultState::default()),
                history_store: RwLock::new(None),
            }),
        }
    }

    /// Bind the session's [`ArtifactArchiveReader`] for resolving MCP `artifact:<uuid>` media.
    pub fn bind_history_store(&self, store: Arc<dyn ArtifactArchiveReader>) {
        if let Ok(mut slot) = self.inner.history_store.write() {
            *slot = Some(store);
        }
    }

    /// Register an already-verified archived `media:sha256:<64hex>` blob without loading it.
    ///
    /// The reference becomes readable through [`Self::snapshot_blobs_for_refs`] and
    /// [`Self::resolve_inline`], which read it through `repo` and re-verify length,
    /// SHA-256 digest, and image magic bytes before promoting it into memory. Its
    /// `size` counts against [`MAX_SESSION_MEDIA_BYTES`] from registration on, while
    /// [`Self::len`] and [`Self::total_bytes`] keep counting resident media only.
    /// Registering a known reference again is a no-op, so duplicates are never
    /// charged twice.
    pub fn register_archived(
        &self,
        reference: &str,
        size: usize,
        repo: Arc<dyn crate::ports::MediaBlobRepository>,
    ) -> Result<(), MediaError> {
        if !is_managed_media_ref(reference) {
            return Err(MediaError::InvalidReference {
                reference: reference.to_owned(),
                reason: "expected media:sha256:<64-lowercase-hex>".into(),
            });
        }
        if size == 0 {
            return Err(MediaError::EmptyFile);
        }
        if size > MAX_IMAGE_BYTES {
            return Err(MediaError::FileTooLarge {
                size_bytes: size as u64,
                max_bytes: MAX_IMAGE_BYTES,
            });
        }

        let mut state = self.inner.state.write().expect("media vault lock poisoned");
        if state.entries.contains_key(reference) || state.archived.contains_key(reference) {
            return Ok(());
        }
        let current_bytes = state.committed_bytes();
        let next_total = current_bytes
            .checked_add(size)
            .ok_or_else(|| quota_exceeded(current_bytes, usize::MAX))?;
        if next_total > MAX_SESSION_MEDIA_BYTES {
            return Err(quota_exceeded(current_bytes, size));
        }
        state
            .archived
            .insert(reference.to_owned(), ArchivedEntry { size, repo });
        state.archived_bytes += size;
        Ok(())
    }

    /// Return whether `reference` is currently present in this vault.
    ///
    /// Registered archives count as present even before their bytes are loaded.
    pub fn contains(&self, reference: &str) -> bool {
        self.inner.state.read().is_ok_and(|state| {
            state.entries.contains_key(reference) || state.archived.contains_key(reference)
        })
    }

    /// Number of unique managed media blobs held in memory.
    pub fn len(&self) -> usize {
        self.inner
            .state
            .read()
            .map_or(0, |state| state.entries.len())
    }

    /// Return whether the vault holds no managed media blobs.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total deduplicated raw bytes currently held in memory.
    ///
    /// Registered archives consume session quota but appear here only once their
    /// bytes have been loaded into memory.
    pub fn total_bytes(&self) -> usize {
        self.inner.state.read().map_or(0, |state| state.total_bytes)
    }

    /// Atomically insert a batch of prepared images if message and session quotas allow.
    pub fn insert_batch(&self, images: &[PreparedImage]) -> Result<Vec<MediaRef>, MediaError> {
        let (refs, _) = self.insert_batch_with_added(images)?;
        Ok(refs)
    }

    /// Insert a single prepared image if session quotas allow.
    pub fn insert_one(&self, image: &PreparedImage) -> Result<MediaRef, MediaError> {
        let mut refs = self.insert_batch(std::slice::from_ref(image))?;
        Ok(refs.pop().expect("single prepared image yields one ref"))
    }

    /// Atomically insert a batch of prepared images and return `(refs, newly_added_keys)`.
    ///
    /// If a later admission step fails, callers can pass `newly_added_keys` to
    /// [`Self::remove_keys`] without disturbing any previously committed media.
    pub fn insert_batch_with_added(
        &self,
        images: &[PreparedImage],
    ) -> Result<(Vec<MediaRef>, Vec<String>), MediaError> {
        if images.len() > MAX_IMAGES_PER_MESSAGE {
            return Err(MediaError::TooManyImages {
                count: images.len(),
                max_images: MAX_IMAGES_PER_MESSAGE,
            });
        }
        for image in images {
            if parse_managed_media_sha256(&image.reference).is_none() {
                return Err(MediaError::InvalidReference {
                    reference: image.reference.clone(),
                    reason: "expected media:sha256:<64-lowercase-hex>".into(),
                });
            }
            if !is_supported_image_mime(image.media_type) {
                return Err(MediaError::UnsupportedFormat);
            }
            if image.bytes.is_empty() {
                return Err(MediaError::EmptyFile);
            }
            if image.bytes.len() > MAX_IMAGE_BYTES || image.bytes.len() != image.size_bytes {
                return Err(MediaError::FileTooLarge {
                    size_bytes: image.bytes.len() as u64,
                    max_bytes: MAX_IMAGE_BYTES,
                });
            }
        }

        let mut state = self.inner.state.write().expect("media vault lock poisoned");
        let mut additional_bytes: usize = 0;
        let mut seen_new: HashSet<&str> = HashSet::new();
        for image in images {
            let reference = image.reference.as_str();
            if state.entries.contains_key(reference)
                || state.archived.contains_key(reference)
                || !seen_new.insert(reference)
            {
                continue;
            }
            additional_bytes = additional_bytes
                .checked_add(image.size_bytes)
                .ok_or_else(|| quota_exceeded(state.committed_bytes(), usize::MAX))?;
        }
        let current_bytes = state.committed_bytes();
        let next_total = current_bytes
            .checked_add(additional_bytes)
            .ok_or_else(|| quota_exceeded(current_bytes, additional_bytes))?;
        if next_total > MAX_SESSION_MEDIA_BYTES {
            return Err(quota_exceeded(current_bytes, additional_bytes));
        }

        let mut added_keys = Vec::with_capacity(seen_new.len());
        let mut refs = Vec::with_capacity(images.len());
        for image in images {
            if !state.entries.contains_key(&image.reference)
                && !state.archived.contains_key(&image.reference)
            {
                state.entries.insert(
                    image.reference.clone(),
                    Arc::new(MediaEntry {
                        media_type: image.media_type,
                        bytes: image.bytes.clone(),
                        base64: OnceLock::new(),
                    }),
                );
                state.total_bytes += image.size_bytes;
                added_keys.push(image.reference.clone());
            }
            refs.push(image.media_ref());
        }
        Ok((refs, added_keys))
    }

    /// Roll back specific keys added by a failed submission.
    pub fn remove_keys(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let mut state = self.inner.state.write().expect("media vault lock poisoned");
        for key in keys {
            if let Some(removed) = state.entries.remove(key) {
                state.total_bytes = state.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
    }

    /// Verify SHA-256, magic bytes, and size limits for a persisted blob and load it into the vault.
    pub fn load_verified_blob(&self, reference: &str, bytes: Vec<u8>) -> Result<(), MediaError> {
        self.promote_verified(reference, bytes).map(|_| ())
    }

    /// Snapshot raw bytes for every `media:sha256:*` reference in `refs`.
    ///
    /// Registered archives are read through their repository outside any vault
    /// lock, verified, and promoted into memory on first use. Fails closed with
    /// [`MediaError::MissingMedia`] if any referenced managed image is neither
    /// resident nor registered.
    pub fn snapshot_blobs_for_refs(
        &self,
        refs: &BTreeSet<String>,
    ) -> Result<Vec<ManagedMediaBlob>, MediaError> {
        let mut blobs = Vec::with_capacity(refs.len());
        for reference in refs {
            if !is_managed_media_ref(reference) {
                continue;
            }
            let entry =
                self.load_managed_entry(reference)?
                    .ok_or_else(|| MediaError::MissingMedia {
                        reference: reference.clone(),
                    })?;
            blobs.push((reference.clone(), entry.bytes.clone()));
        }
        Ok(blobs)
    }

    /// Resolve a `media:sha256:<64hex>` or `artifact:<uuid>` reference into `(media_type, base64_data)`
    /// using this vault's default bound [`ArtifactArchiveReader`], if any.
    pub fn resolve_inline(&self, reference: &str, media_type: &str) -> Option<(String, String)> {
        self.resolve_inline_with_archive(reference, media_type, None)
    }

    /// Resolve a `media:sha256:<64hex>` or `artifact:<uuid>` reference into `(media_type, base64_data)`,
    /// preferring the caller-supplied agent `archive` for `artifact:<uuid>` lookups before falling back
    /// to this vault's default bound [`ArtifactArchiveReader`].
    pub fn resolve_inline_with_archive(
        &self,
        reference: &str,
        media_type: &str,
        archive: Option<&dyn ArtifactArchiveReader>,
    ) -> Option<(String, String)> {
        if is_managed_media_ref(reference) {
            let entry = self.load_managed_entry(reference).ok()??;
            if !media_type.eq_ignore_ascii_case(entry.media_type) {
                return None;
            }
            let data_base64 = entry
                .base64
                .get_or_init(|| base64::engine::general_purpose::STANDARD.encode(&entry.bytes))
                .clone();
            return Some((entry.media_type.to_owned(), data_base64));
        }

        if let Ok(artifact_id) = parse_spilled_artifact_id(reference) {
            if !is_supported_artifact_media_mime(media_type) {
                return None;
            }
            let bytes = match archive {
                Some(reader) => reader
                    .read_artifact_bytes(artifact_id, MAX_IMAGE_BYTES)
                    .ok()??,
                None => {
                    let store = self.inner.history_store.read().ok()?.clone()?;
                    store
                        .read_artifact_bytes(artifact_id, MAX_IMAGE_BYTES)
                        .ok()??
                }
            };
            if bytes.is_empty() {
                return None;
            }
            let data_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            return Some((media_type.to_owned(), data_base64));
        }

        None
    }

    // Take one snapshot so concurrent promotion cannot look like a missing key.
    fn load_managed_entry(&self, reference: &str) -> Result<Option<Arc<MediaEntry>>, MediaError> {
        let repo = {
            let state = self.inner.state.read().expect("media vault lock poisoned");
            if let Some(entry) = state.entries.get(reference) {
                return Ok(Some(entry.clone()));
            }
            let Some(archived) = state.archived.get(reference) else {
                return Ok(None);
            };
            archived.repo.clone()
        };
        let bytes = repo
            .read_managed_blob(reference)
            .map_err(|err| MediaError::CorruptMedia {
                reference: reference.to_owned(),
                reason: format!("failed to read archived media blob: {err}"),
            })?
            .ok_or_else(|| MediaError::MissingMedia {
                reference: reference.to_owned(),
            })?;
        self.promote_verified(reference, bytes).map(Some)
    }

    /// Verify `bytes` against `reference` and promote them into memory.
    ///
    /// Promotion replaces any registered archive entry for the same reference, so
    /// its bytes stay charged exactly once against [`MAX_SESSION_MEDIA_BYTES`].
    fn promote_verified(
        &self,
        reference: &str,
        bytes: Vec<u8>,
    ) -> Result<Arc<MediaEntry>, MediaError> {
        let media_type = verify_managed_blob(reference, &bytes)?;
        let size = bytes.len();
        let mut state = self.inner.state.write().expect("media vault lock poisoned");
        if let Some(entry) = state.entries.get(reference) {
            return Ok(Arc::clone(entry));
        }
        let charged = match state.archived.get(reference) {
            Some(archived) if archived.size != size => {
                return Err(MediaError::CorruptMedia {
                    reference: reference.to_owned(),
                    reason: format!(
                        "archived media blob is {size} bytes but was registered as {} bytes",
                        archived.size
                    ),
                });
            }
            Some(archived) => archived.size,
            None => 0,
        };
        let current_bytes = state.committed_bytes();
        let additional_bytes = size.saturating_sub(charged);
        let next_resident = state
            .total_bytes
            .checked_add(size)
            .ok_or_else(|| quota_exceeded(current_bytes, additional_bytes))?;
        let next_archived = state.archived_bytes.saturating_sub(charged);
        if next_resident.saturating_add(next_archived) > MAX_SESSION_MEDIA_BYTES {
            return Err(quota_exceeded(current_bytes, additional_bytes));
        }

        let entry = Arc::new(MediaEntry {
            media_type,
            bytes: Arc::from(bytes),
            base64: OnceLock::new(),
        });
        state.archived.remove(reference);
        state.archived_bytes = next_archived;
        state.total_bytes = next_resident;
        state
            .entries
            .insert(reference.to_owned(), Arc::clone(&entry));
        Ok(entry)
    }
}
