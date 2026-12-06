//! Custom Markdown slash commands discovered from user and trusted workspace directories.
//!
//! Commands are pure-text templates with quote-aware positional (`$1`..`$9`) and
//! full-argument (`$ARGUMENTS`) substitution, strictly without shell execution.

mod discovery;
mod expand;
mod types;

#[cfg(test)]
mod tests;

pub use discovery::{MAX_COMMAND_FILE_BYTES, MAX_CUSTOM_COMMANDS};
pub use expand::expand_command_template;
pub use types::{
    CommandDiagnostic, CommandDiagnosticKind, CommandDiscovery, CommandScope, CustomCommand,
};
