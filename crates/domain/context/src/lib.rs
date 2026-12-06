//! Pure domain context bounded context: session prelude, compaction, history
//! expansion, dynamic reminders, managed media vault, material contracts, and
//! pure GFM export for TARS.
//!
//! `tars-context` sits in Ring 1 above `tars-kernel`, `tars-catalog`, and
//! `tars-governance`, with hexagonal persistence/runtime ports and zero dependencies
//! on `rusqlite`, `reqwest`, `rquickjs`, `toml`, `ratatui`, `causa-provider`,
//! `causa-runtime`, `causa-extension`, `tars-sandbox`, or `tars-execution`.
#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod compact;
pub mod export;
pub mod material;
pub mod media;
pub mod ports;
pub mod prelude;
pub mod reminder;
