//! Sandboxed read-only JavaScript orchestration (`run_code`) re-exported from `tars-extensions`.

#[allow(unused_imports)]
pub(crate) use tars_extensions::code_execution::{
    BuiltinBindings, ReadOnlySubcallProvider, RunCodeTool, SandboxToolDescriptor, SubcallError,
    SubcallHost,
};
#[cfg(test)]
pub(crate) use tars_extensions::code_execution::{host, sandbox, tool};

#[cfg(test)]
mod tests;
