//! Runtime checks for third-party tools and consent-gated installation.
//!
//! The sandboxed search tool runs `rg` (ripgrep) as an external program
//! instead of searching inside the process. TARS does not bundle or silently
//! install that program: the release is pinned in [`RipgrepAsset`], resolved
//! from the shared configuration at startup, and only downloaded after an
//! explicit yes.

pub mod download;
pub mod manifest;
pub mod status;

pub use download::{DownloadError, InstallError, install_managed_rg, install_managed_rg_with};
pub use manifest::{
    RIPGREP_ASSETS, RIPGREP_VERSION, RipgrepAsset, managed_dir_name, ripgrep_asset, ripgrep_target,
};
pub use status::{
    ExternalTools, MIN_SYSTEM_MAJOR, ToolEnvironment, ToolSource, ToolSourceError, ToolState,
    ToolStatus, managed_rg_path, resolve_process,
};
