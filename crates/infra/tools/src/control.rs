//! Shared cancellation, counters, error mapping, and text/encoding helpers for operations.
// Workspace tools run on Unix and Windows; elsewhere this code is compiled but unused.
#![cfg_attr(
    not(any(unix, windows)),
    allow(dead_code, unused_imports, unused_variables)
)]

use crate::resources::Counters;
use crate::workspace::WorkspaceError;
use causa::kernel::{CallControl, ControlError, ToolResultStatus};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Cooperative cancellation, deadline, and counter context passed to filesystem operations.
pub struct OperationControl {
    /// Causa call control handle for deadline/cancellation polling.
    pub call: CallControl,
    /// Drop-linked cancellation token for the current tool invocation.
    pub dropstop: CancellationToken,
    /// Session-scoped tool execution counters.
    pub counters: Arc<Counters>,
    /// Host-scoped tool execution counters.
    pub host_counters: Arc<Counters>,
}

impl OperationControl {
    /// Return `Err(OperationError::Control(..))` if cancelled or timed out.
    pub fn check(&self) -> Result<(), OperationError> {
        if self.dropstop.is_cancelled() {
            return Err(OperationError::Control(ControlError::Cancelled));
        }
        self.call.check().map_err(OperationError::Control)
    }
}

/// Failure produced while validating or executing a workspace filesystem operation.
#[derive(Debug, thiserror::Error)]
pub enum OperationError {
    /// Pinned workspace path syntax or access violation.
    #[error("{0}")]
    Access(#[from] WorkspaceError),
    /// Cancellation or execution timeout.
    #[error("{0}")]
    Control(#[from] ControlError),
    /// File is binary or non-UTF-8 and not a supported image format.
    #[error(
        "file content is binary or invalid UTF-8 (supported image formats: PNG, JPEG, GIF, WebP)"
    )]
    UnsupportedContent,
    /// Semantic precondition or parameter validation failure.
    #[error("{0}")]
    Rejected(String),
    /// Runtime execution or I/O failure.
    #[error("{0}")]
    Failed(String),
}

impl OperationError {
    /// Map this error to a [`ToolResultStatus`].
    pub fn status(&self) -> ToolResultStatus {
        match self {
            Self::Access(WorkspaceError::InvalidPath | WorkspaceError::Forbidden) => {
                ToolResultStatus::Rejected
            }
            Self::Control(ControlError::Cancelled) => ToolResultStatus::Cancelled,
            Self::Control(ControlError::TimedOut) => ToolResultStatus::TimedOut,
            Self::Rejected(_) => ToolResultStatus::Rejected,
            Self::Failed(_) => ToolResultStatus::Failed,
            _ => ToolResultStatus::Failed,
        }
    }
}

/// Exact byte length of `ch` inside a serialized `serde_json` string literal.
pub fn json_escaped_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(crate) fn fits(value: &Value, limit: usize) -> bool {
    serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= limit.saturating_sub(1024))
}

#[cfg(any(unix, windows))]
pub(crate) fn is_crlf(content: &str) -> bool {
    let bytes = content.as_bytes();
    let has_crlf = bytes.windows(2).any(|w| w == b"\r\n");
    if !has_crlf {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            return false;
        }
    }
    true
}

#[cfg(any(unix, windows))]
pub(crate) fn normalize_lone_lf_to_crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut prev = '\0';
    for ch in s.chars() {
        if ch == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(ch);
        prev = ch;
    }
    out
}
