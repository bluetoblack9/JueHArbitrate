//! `arbitrate-tui`: pure-Rust Ratatui inline terminal runtime, Elm architecture core,
//! cross-layer port traits, and deterministic `TestBackend` harness.

pub mod clipimage;
pub mod commands;
pub mod distill_modal;
pub mod elm;
pub mod loop_driver;
pub mod markdown;
pub mod menu;
pub mod modal;
pub mod observe;
pub mod ports;
pub mod terminal;
pub mod test_driver;

pub mod agent_stream;
pub mod banner;
pub mod filepicker;
pub mod input;
pub mod keylog;
pub mod keynorm;
pub mod model;
pub mod msg;
pub mod paste;
pub mod placeholder;
pub mod probe;
pub mod render;
pub mod replay;
pub mod review;
pub mod statusbar;
pub mod styles;
pub mod summary;

mod goal;
mod interaction;
mod key_handler;
mod layout;
pub mod run;
mod update;
pub use run::run;
