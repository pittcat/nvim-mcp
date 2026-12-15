pub mod client;
mod connection;
pub mod discovery;
mod error;
pub mod identity;
pub mod monitor;
pub mod selection;

#[cfg(test)]
pub mod integration_tests;

pub use client::{
    DocumentExpectation, DocumentIdentifier, NeovimClient, NeovimClientTrait, Position,
    string_or_struct,
};

pub use discovery::{DiscoveryOptions, discover_instances};
pub use error::NeovimError;
pub use identity::{IdentityScope, InstanceIdentity, probe_identity};
