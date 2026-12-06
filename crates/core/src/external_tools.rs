//! Runtime checks for third-party tools and consent-gated installation
//! (re-exported from `tars-tools`).

pub use tars_tools::external_tools::{
    DownloadError, ExternalTools, InstallError, MIN_SYSTEM_MAJOR, RIPGREP_ASSETS, RIPGREP_VERSION,
    RipgrepAsset, ToolEnvironment, ToolSource, ToolSourceError, ToolState, ToolStatus,
    install_managed_rg, install_managed_rg_with, managed_dir_name, managed_rg_path,
    resolve_process, ripgrep_asset, ripgrep_target,
};
