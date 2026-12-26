//! Feature mechanics: each module does one job and knows nothing of the session. The glue that
//! plugs them into the loop is `core::features`.

pub mod attachments;
pub mod bg;
pub mod channel;
pub mod children;
pub mod gates;
pub mod herdr;
pub mod mcp;
pub mod memory;
pub mod names;
pub mod notify;
pub mod sources;
pub mod state;
