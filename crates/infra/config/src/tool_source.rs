//! External tool source selector (`[external_tools] rg`) shared by configuration and tool resolution.

use std::fmt;
use std::path::{Path, PathBuf};

/// Where the configured `rg` executable comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ToolSource {
    /// Prefer a valid SHA-256-verified managed copy; otherwise fall back to a
    /// compatible `rg >= 14` on `PATH`, or offer managed installation.
    #[default]
    Auto,
    /// The copy TARS installs under the user TARS directory, pinned by SHA-256.
    Managed,
    /// The first `rg` found on `PATH` when TARS starts.
    System,
    /// An absolute path written in `[external_tools]`.
    Path(PathBuf),
}

impl ToolSource {
    /// Parse one `[external_tools] rg` value.
    pub fn parse(value: &str) -> Result<Self, ToolSourceError> {
        let value = value.trim();
        match value {
            "auto" => Ok(Self::Auto),
            "managed" => Ok(Self::Managed),
            "system" => Ok(Self::System),
            path if !path.is_empty() && Path::new(path).is_absolute() => {
                Ok(Self::Path(PathBuf::from(path)))
            }
            _ => Err(ToolSourceError),
        }
    }

    /// Stable source name used by status output and `--json`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Managed => "managed",
            Self::System => "system",
            Self::Path(_) => "path",
        }
    }
}

impl fmt::Display for ToolSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => formatter.write_str("auto"),
            Self::Managed => formatter.write_str("managed"),
            Self::System => formatter.write_str("system"),
            Self::Path(path) => write!(formatter, "{}", path.display()),
        }
    }
}

/// Why an `[external_tools] rg` value is not a usable source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("must be \"auto\", \"managed\", \"system\", or an absolute path")]
pub struct ToolSourceError;
