pub mod evidence;
pub mod http_transport;
pub mod logging;
mod neovim;
mod server;
pub mod surface;

#[cfg(test)]
pub mod test_utils;

pub mod monitor {
    pub use crate::neovim::monitor::{
        DEFAULT_WATCH_INTERVAL, DepartReason, InstanceSnapshot, MonitorEvent, MonitorOptions,
        SnapshotStatus, WatchRunner,
    };
}
pub use neovim::discovery::current_project_root;
pub use neovim::selection::{
    BufferSummary, InstanceList, InstanceSummary, SelectionCriteria, SelectionResolution,
    buffer_summary, list_instances, resolve_instances,
};
pub use server::{
    NeovimMcpServer,
    core::{
        ConnectionRecord, TargetKind, auto_connect_current_project_targets,
        auto_connect_single_target, classify_target,
    },
};

pub type Result<T> = std::result::Result<T, ServerError>;

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("MCP protocol error: {0}")]
    Mcp(#[from] rmcp::ErrorData),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Server error: {0}")]
    Server(String),
}
