pub mod client;
mod connection;
mod error;
pub mod identity;

#[cfg(test)]
pub mod integration_tests;

pub use client::{DocumentIdentifier, NeovimClient, NeovimClientTrait, Position, string_or_struct};

pub use error::NeovimError;
pub use identity::{IdentityScope, InstanceIdentity, probe_identity};
