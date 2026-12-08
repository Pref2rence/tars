//! Self-upgrade orchestration for the `tars` binary
//! (re-exported from `tars-tools`).

pub use tars_tools::self_update::{
    DEFAULT_RELEASE_BASE_URL, DownloadProgress, SelfUpdateError, UpdateCheck, UpdateOutcome,
    apply_update, apply_update_with_progress, check_for_update, release_target,
    verify_install_target_writable,
};
