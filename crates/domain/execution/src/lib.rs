//! Pure domain execution bounded context: turn execution engine, usage tracking,
//! unified event bus & causal inbox, and multi-agent collaboration tools.
//!
//! `tars-execution` sits above `tars-kernel` and `tars-catalog` with strict
//! 4-layer intra-crate ordering (`collaboration -> events -> session -> usage`)
//! and zero database, HTTP client, TOML, or terminal UI dependencies.
#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod collaboration;
pub mod events;
pub mod session;
pub mod usage;
