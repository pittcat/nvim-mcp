#[derive(Debug, thiserror::Error)]
pub enum NeovimError {
    #[error("Connection error: {0}")]
    Connection(String),
    #[error("API error: {0}")]
    Api(String),
    /// The caller stopped waiting before Neovim answered. The Lua code may
    /// still be running inside Neovim; callers must not retry automatically.
    #[error("Timeout: {0}")]
    Timeout(String),
    /// The RPC answer could not be represented as JSON without loss.
    #[error("Conversion error: {0}")]
    Conversion(String),
}

impl NeovimError {
    /// Stable machine-readable kind used in MCP error payloads.
    pub fn kind(&self) -> &'static str {
        match self {
            NeovimError::Connection(_) => "connection_lost",
            NeovimError::Api(_) => "api_error",
            NeovimError::Timeout(_) => "timeout",
            NeovimError::Conversion(_) => "conversion_error",
        }
    }
}

impl From<std::io::Error> for NeovimError {
    fn from(err: std::io::Error) -> Self {
        NeovimError::Connection(err.to_string())
    }
}

impl From<nvim_rs::error::CallError> for NeovimError {
    fn from(err: nvim_rs::error::CallError) -> Self {
        if err.is_channel_closed() {
            NeovimError::Connection(format!("Neovim connection lost: {err}"))
        } else {
            NeovimError::Api(err.to_string())
        }
    }
}
