//! Explicit material files, independent of sessions and work records.

mod file;

#[cfg(test)]
mod tests;

pub use file::{
    ExportedMaterials, MAX_IMPORT_BYTES, SavedMaterial, load, load_session_materials,
    load_with_media, load_with_references, media_sidecar_dir, save, save_new, save_new_with_media,
    save_with_references,
};
pub use tars_context::material::{
    DETACHED_HISTORY_NOTE, MaterialError, MaterialReference, detach_history_references, references,
};
pub(crate) use tars_context::material::{
    decode_stored, is_history_reference, validate_managed_references,
};
