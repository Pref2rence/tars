//! Session-scoped background shell process registry, bounded output ring buffer,
//! and model-facing `read_command_output` / `stop_command` tools.

mod capture;
mod registry;
mod tools;

#[cfg(test)]
mod tests;

pub use capture::{
    DEFAULT_BACKGROUND_BUFFER_BYTES, LiveOutputCapture, OutputSlice, sanitize_output_bytes,
};
pub use registry::{
    BackgroundReadOutcome, BackgroundShellCompletion, BackgroundShellHooks, BackgroundShellInfo,
    BackgroundShellRegistry, BackgroundShellStatus, MAX_BACKGROUND_SHELLS, StopShellError,
};
pub use tools::{
    ReadCommandOutputTool, StopCommandTool, read_command_output_tool_definition,
    stop_command_tool_definition,
};
