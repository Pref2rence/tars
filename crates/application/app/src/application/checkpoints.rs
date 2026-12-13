//! Turn checkpoint capture, workspace `/diff` aggregation, and safe `/rewind`.

mod capture;
mod git_diff;
mod history;
mod rewind;

pub(crate) use capture::{build_pending_anchor, finalize_turn_checkpoint};
