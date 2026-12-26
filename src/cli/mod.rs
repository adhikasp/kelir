//! The command line: argument types and the commands that are clients of a session. Nothing below
//! this module imports from it.

pub mod args;
pub mod attach;
pub mod bg;
pub mod channel;
pub mod children;
pub mod ctl;
pub mod doctor;
pub mod mcp;
pub mod models;
pub mod named_run;
pub mod run;
pub mod sessions;
pub mod state;
pub mod tui;
