//! Integration tests filed by feature: `context`.

#[path = "context_core.rs"]
pub(super) mod context_core;

#[path = "context_wire.rs"]
mod context_wire;

#[path = "context_reads.rs"]
mod context_reads;

#[path = "context_metrics.rs"]
mod context_metrics;

#[path = "context_herdr.rs"]
mod context_herdr;

#[path = "context_herdr_adversarial.rs"]
mod context_herdr_adversarial;

#[path = "context_memory.rs"]
mod context_memory;
