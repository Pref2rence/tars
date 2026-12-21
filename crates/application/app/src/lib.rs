//! Internal application modules shared by the TARS executable and its consumers.
//!
//! This package is not published as a Rust SDK. Causa owns material contracts
//! and individual runs; TARS owns work admission, sessions and explicit storage.
#![deny(unsafe_code)]
#![deny(missing_docs)]

pub mod application;
pub(crate) mod assembly;
pub mod doctor;
pub mod export;
pub mod material;
pub mod workspace_profile;

pub use application::{MAX_SESSION_TITLE_CHARS, agent, validate_session_title};
