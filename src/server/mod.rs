pub mod collaboration;
pub mod core;
pub mod debug;
pub mod diagnosis;
pub mod execution;
mod hybrid_router;
pub(crate) mod lua_tools;
pub mod reduction;
mod resources;
pub(crate) mod subscriptions;
pub mod theme;
pub(crate) mod tools;

#[cfg(test)]
mod integration_tests;

pub use core::NeovimMcpServer;
