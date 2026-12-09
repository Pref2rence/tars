//! Handle-relative filesystem tool execution dispatch (read, write, edit, find).

// Workspace tools run on Unix and Windows; elsewhere this code is compiled but unused.
#![cfg_attr(
    not(any(unix, windows)),
    allow(dead_code, unused_imports, unused_variables)
)]

mod read;
mod write;

pub use self::write::{execute_prepared_write, precheck_edit, precheck_write};
pub use crate::control::{OperationControl, OperationError, json_escaped_len};

use crate::parameters::Params;
#[cfg(any(test, feature = "test-support"))]
use crate::protected::TestGate;
#[cfg(not(any(unix, windows)))]
use crate::workspace::WorkspaceError;
use crate::workspace::{FileIdentity, FileVersion, Workspace};
use serde_json::Value;
use std::collections::HashMap;
#[cfg(any(test, feature = "test-support"))]
use std::sync::Arc;
use std::sync::Mutex;
use tars_context::media::MediaVault;
use tars_kernel::definition::{WorkspaceToolLimits, WriteToolLimits};

/// Execute a synchronous workspace filesystem operation (`list_directory`,
/// `read_file`, `find_files`, `write_file`, or `edit_file`).
#[allow(clippy::too_many_arguments)]
pub fn run(
    workspace: &Workspace,
    params: &Params,
    limits: &WorkspaceToolLimits,
    write_limits: &WriteToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    control: &OperationControl,
    #[cfg(any(test, feature = "test-support"))] write_gate: &Mutex<Option<Arc<TestGate>>>,
) -> Result<Value, OperationError> {
    control.check()?;
    #[cfg(any(unix, windows))]
    match params {
        Params::List(p) => self::read::list(workspace, p, limits, control),
        Params::Read(p) => self::read::read_with_default_lines(
            workspace,
            p,
            limits,
            observations,
            1000,
            None,
            false,
            control,
        )
        .map(|(content, _)| content),
        Params::Search(_) => Err(OperationError::Rejected(
            "search_text must use the sandboxed search executor".into(),
        )),
        Params::Find(p) => crate::find::find_files(workspace, p, limits, control),
        Params::Write(p) => self::write::write_operation(
            workspace,
            p,
            limits,
            write_limits,
            observations,
            control,
            #[cfg(any(test, feature = "test-support"))]
            write_gate,
        ),
        Params::Edit(p) => self::write::edit_operation(
            workspace,
            p,
            limits,
            write_limits,
            observations,
            control,
            #[cfg(any(test, feature = "test-support"))]
            write_gate,
        ),
        Params::Command(_) => Err(OperationError::Rejected(
            "run_command must use the sandboxed command executor".into(),
        )),
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (
            workspace,
            params,
            limits,
            write_limits,
            observations,
            control,
        );
        Err(WorkspaceError::UnsupportedPlatform.into())
    }
}

/// Execute a read-only filesystem operation (`list_directory`, `read_file`, or
/// `find_files`) with an explicit default line cap for `read_file`.
#[allow(clippy::too_many_arguments)]
pub fn run_readonly(
    workspace: &Workspace,
    params: &Params,
    limits: &WorkspaceToolLimits,
    observations: &Mutex<HashMap<FileIdentity, FileVersion>>,
    default_read_lines: usize,
    media_vault: Option<&MediaVault>,
    allow_media: bool,
    control: &OperationControl,
) -> Result<(Value, Vec<causa::kernel::MediaRef>), OperationError> {
    control.check()?;
    #[cfg(any(unix, windows))]
    match params {
        Params::List(p) => self::read::list(workspace, p, limits, control).map(|v| (v, Vec::new())),
        Params::Read(p) => self::read::read_with_default_lines(
            workspace,
            p,
            limits,
            observations,
            default_read_lines,
            media_vault,
            allow_media,
            control,
        ),
        Params::Find(p) => {
            crate::find::find_files(workspace, p, limits, control).map(|v| (v, Vec::new()))
        }
        _ => Err(OperationError::Rejected(
            "only read-only filesystem operations are allowed".into(),
        )),
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (
            workspace,
            params,
            limits,
            observations,
            default_read_lines,
            media_vault,
            allow_media,
            control,
        );
        Err(WorkspaceError::UnsupportedPlatform.into())
    }
}
