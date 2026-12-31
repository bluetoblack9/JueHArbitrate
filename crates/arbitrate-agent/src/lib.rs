//! Session-scoped agent loop, prompt preparation and execution hooks.

pub const TOOL_ERROR_PREFIX: &str = "tool error: ";

pub mod agent;
pub mod autopilot;
pub mod goal;

/// A completed run, ready for best-effort delivery by the host.
#[derive(Debug, Clone)]
pub struct Notification {
    pub event: String,
    pub title: String,
    pub body: String,
}
pub mod events;
pub mod plan_bridge;
pub mod session;
pub mod subagent;
mod translate;
pub use agent::{Agent, AgentConfig, Lane};
pub use events::Event;

pub mod distill;
pub mod dream;
mod dream_auto;
pub mod fileroute;
pub mod friction;
pub mod hooks;
pub mod hooksconfig;
pub mod memory_hook;
pub mod skilldistill;
pub mod suggester;
pub mod sysprompt;
