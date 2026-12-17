//! Command-line entry point. Agent execution is implemented separately.

mod acp;
mod approval;
mod auth;
mod command;
mod completions;
mod configuration;
mod doctor;
mod execute;
mod io;
mod managed_execution;
mod mcp;
mod options;
mod output_format;
mod print;
mod session;
mod tools;
mod trust;
mod update;
pub(crate) mod usage_json;

pub(crate) use command::run;
