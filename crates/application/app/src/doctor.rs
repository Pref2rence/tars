//! Read-only, zero-network environment and configuration diagnostics (`/doctor`).
//!
//! All checks inspect only local state (process environment, configuration,
//! SQLite metadata in read-only mode, filesystem permissions, and binary
//! availability) without making network requests, writing files, spawning
//! untrusted MCP servers, or echoing credential values.

mod config;
mod extensions;
mod runtime;
mod storage;
mod types;
mod workspace;
mod workspace_tars;

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;

#[cfg(test)]
#[allow(unused_imports)]
use self::runtime::command_exists_without_spawning;
#[cfg(all(test, unix))]
use std::path::PathBuf;
#[cfg(test)]
use std::{fs, path::Path};
#[cfg(test)]
use tars_tools::external_tools::ExternalTools;

pub use self::types::{DoctorInput, DoctorItem, DoctorReport, DoctorStatus};

use self::config::{check_config, check_credentials};
use self::extensions::check_permissions_mcp_prelude;
use self::runtime::check_runtime;
use self::storage::check_storage;
use self::workspace::{check_external_tools, check_sandbox, check_workspace_and_tools};
use tars_sandbox::{Sandbox, SandboxStatus};

/// Run read-only, zero-network diagnostics across runtime, configuration,
/// credentials, storage, workspace tools, sandbox, external tools, permissions,
/// MCP, and prelude assets.
pub fn run_diagnostics(input: &DoctorInput<'_>) -> DoctorReport {
    let mut items = Vec::new();

    check_runtime(input, &mut items);
    let resolved_profile = check_config(input, &mut items);
    check_credentials(input, resolved_profile.as_ref(), &mut items);
    check_storage(input, &mut items);

    let probed_sandbox = match input.sandbox {
        Some(status) => status.clone(),
        None => match Sandbox::open() {
            Ok(sb) => SandboxStatus::Available(sb.report().clone()),
            Err(err) => SandboxStatus::Unavailable(err),
        },
    };

    check_workspace_and_tools(
        input,
        resolved_profile.as_ref(),
        &probed_sandbox,
        &mut items,
    );
    check_sandbox(&probed_sandbox, &mut items);
    check_external_tools(input, &mut items);
    check_permissions_mcp_prelude(input, resolved_profile.as_ref(), &mut items);

    DoctorReport { items }
}
