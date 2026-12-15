use std::sync::Arc;

use nvim_rs::{Neovim, compat::tokio::Compat, error::LoopError};
use tokio::io::{AsyncWrite, WriteHalf};
use tokio::task::JoinHandle;

/// Result of the task that drives the msgpack-rpc loop of one connection.
pub type IoHandler = Arc<JoinHandle<Result<Result<(), Box<LoopError>>, tokio::task::JoinError>>>;

pub struct NeovimConnection<T>
where
    T: AsyncWrite + Send + 'static,
{
    pub nvim: Neovim<Compat<WriteHalf<T>>>,
    pub io_handler: IoHandler,
    pub target: String,
}

impl<T> Clone for NeovimConnection<T>
where
    T: AsyncWrite + Send + 'static,
{
    fn clone(&self) -> Self {
        Self {
            nvim: self.nvim.clone(),
            io_handler: Arc::clone(&self.io_handler),
            target: self.target.clone(),
        }
    }
}

impl<T> NeovimConnection<T>
where
    T: AsyncWrite + Send + 'static,
{
    pub fn new(nvim: Neovim<Compat<WriteHalf<T>>>, io_handler: IoHandler, target: String) -> Self {
        Self {
            nvim,
            io_handler,
            target,
        }
    }

    pub fn target(&self) -> &str {
        &self.target
    }
}
