//! Gates: the only way a veto or a nudge enters the core.
//! A gate is an executable the session runs at one of six named events. It gets the event as
//! JSON on stdin and may answer `allow`, `deny` or `rewrite` as JSON on stdout.
//! Opinions ("verify before you claim", "check the note you edited") live in gates, never in the core.

pub mod config;
pub mod decision;
pub mod limits;
pub mod runner;

pub use config::*;
pub use decision::*;
pub use limits::*;
pub use runner::*;
