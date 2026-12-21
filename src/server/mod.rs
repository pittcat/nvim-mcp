pub mod collaboration;
pub mod core;
pub mod debug;
pub mod diagnosis;
pub mod execution;
pub mod reduction;
mod hybrid_router;
pub(crate) mod lua_tools;
mod resources;
pub(crate) mod subscriptions;
pub(crate) mod tools;

#[cfg(test)]
mod integration_tests;

pub use core::NeovimMcpServer;
