//! Pure domain catalog bounded context: agent presets, custom commands, and skills.
//!
//! `tars-catalog` sits in Ring 1 above `tars-kernel` and has zero dependencies on
//! storage, configuration files, sandboxes, or session progress internals.
#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod agents;
pub mod commands;
pub mod skills;
