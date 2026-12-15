//! Diagnostic report data types, inputs, and shared item helpers.

use std::path::Path;
use tars_config::Config;
use tars_kernel::definition::{SessionDefinition, WorkspaceTool};
use tars_sandbox::SandboxStatus;
use tars_tools::external_tools::ExternalTools;

/// Severity outcome of an individual diagnostic check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoctorStatus {
    /// Check passed with no issues.
    Ok,
    /// Non-fatal condition or optional capability that may degrade behavior.
    Warn,
    /// Misconfiguration or missing requirement that blocks normal operation.
    Fail,
}

impl DoctorStatus {
    /// Stable short status tag rendered in diagnostic reports.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Ok => "[ok]",
            Self::Warn => "[warn]",
            Self::Fail => "[fail]",
        }
    }
}

/// A single diagnostic check result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorItem {
    /// Coarse diagnostic section (e.g. `"runtime"`, `"config"`, `"credentials"`).
    pub category: &'static str,
    /// Human-readable check label.
    pub label: String,
    /// Outcome status.
    pub status: DoctorStatus,
    /// Concise factual description (never contains secret values).
    pub detail: String,
    /// Optional actionable remediation hint.
    pub hint: Option<String>,
}

/// Complete read-only diagnostic report returned by [`super::run_diagnostics`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DoctorReport {
    /// Ordered list of diagnostic check items.
    pub items: Vec<DoctorItem>,
}

impl DoctorReport {
    /// Count items with [`DoctorStatus::Ok`].
    pub fn ok_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.status == DoctorStatus::Ok)
            .count()
    }

    /// Count items with [`DoctorStatus::Warn`].
    pub fn warn_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.status == DoctorStatus::Warn)
            .count()
    }

    /// Count items with [`DoctorStatus::Fail`].
    pub fn fail_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.status == DoctorStatus::Fail)
            .count()
    }

    /// Render the report into human-readable `[ok]` / `[warn]` / `[fail]` lines
    /// followed by a summary line.
    pub fn format_lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.items.len() * 2 + 1);
        for item in &self.items {
            lines.push(format!(
                "{} [{}] {}: {}",
                item.status.tag(),
                item.category,
                item.label,
                item.detail
            ));
            if let Some(hint) = &item.hint {
                lines.push(format!("       hint: {hint}"));
            }
        }
        lines.push(format!(
            "Summary: {} ok, {} warn, {} fail",
            self.ok_count(),
            self.warn_count(),
            self.fail_count()
        ));
        lines
    }
}

/// Explicit inputs passed to [`super::run_diagnostics`].
pub struct DoctorInput<'a> {
    /// Running TARS application version string.
    pub version: &'a str,
    /// Loaded startup configuration.
    pub config: &'a Config,
    /// Explicit configuration file path if known, otherwise `config.source()` is inspected.
    pub config_path: Option<&'a Path>,
    /// Whether configuration loading was disabled via `--no-config`.
    pub config_disabled: bool,
    /// Selected profile name, or `None` to inspect the configured default profile.
    pub profile: Option<&'a str>,
    /// Target store root directory.
    pub store_dir: &'a Path,
    /// Target recovery output directory.
    pub recovery_dir: &'a Path,
    /// Active or explicitly selected workspace root, if any.
    pub workspace_root: Option<&'a Path>,
    /// Active workspace tool selection, if overriding the profile's list.
    pub active_tools: Option<&'a [WorkspaceTool]>,
    /// Pre-probed sandbox status, or `None` to probe `Sandbox::open()` directly.
    pub sandbox: Option<&'a SandboxStatus>,
    /// Pre-resolved external tools status, or `None` to resolve from `config`.
    pub external_tools: Option<&'a ExternalTools>,
    /// Optional path to user-level `permissions.toml`.
    pub user_rules_path: Option<&'a Path>,
    /// Optional path to isolated `credentials.toml`.
    pub credentials_path: Option<&'a Path>,
}

pub(super) fn push_item(
    items: &mut Vec<DoctorItem>,
    category: &'static str,
    label: impl Into<String>,
    status: DoctorStatus,
    detail: impl Into<String>,
    hint: Option<String>,
) {
    items.push(DoctorItem {
        category,
        label: label.into(),
        status,
        detail: detail.into(),
        hint,
    });
}

pub(super) fn effective_workspace_root<'a>(
    input: &'a DoctorInput<'a>,
    resolved_profile: Option<&'a SessionDefinition>,
) -> Option<&'a Path> {
    input
        .workspace_root
        .or_else(|| resolved_profile.and_then(|def| def.workspace_root.as_deref()))
}
