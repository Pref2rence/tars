//! Shared foundational contracts, identifiers, and pure specifications for TARS.
//!
//! `tars-kernel` sits at Ring 0 of the workspace topology with zero direct
//! async runtime, database, HTTP client, JavaScript runtime, or terminal UI
//! dependencies (only `causa` `protocol`/`kernel` value contracts).
#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod definition;
pub mod history;
pub mod ids;
pub mod policy;
pub mod ports;
pub mod sources;
pub mod time;
pub mod tool;
pub mod workspace_path;
