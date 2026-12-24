//! Session-scoped agent loop, prompt preparation and execution hooks.

pub const TOOL_ERROR_PREFIX: &str = "tool error: ";

pub mod agent;
pub mod events;
pub mod plan_bridge;
pub mod session;
pub mod subagent;
mod translate;
pub use agent::{Agent, AgentConfig, Lane};
pub use events::Event;

pub mod distill;
pub mod fileroute;
pub mod friction;
pub mod hooks;
pub mod hooksconfig;
pub mod memory_hook;
pub mod skilldistill;
pub mod suggester;
pub mod sysprompt;
