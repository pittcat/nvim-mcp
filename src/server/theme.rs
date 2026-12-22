//! Read-only theme and color inspection for Neovim instances.
//!
//! Each query is one bounded Lua probe pinned to a connection generation and
//! an explicit position. Results are evidence envelopes; colors keep their
//! source (`observed`, `inferred` or `unknown`) and basis, and unknown colors
//! never invent a HEX value.

use rmcp::ErrorData as McpError;
use serde::Deserialize;
use serde_json::{Value, json};

use super::core::NeovimMcpServer;
use super::debug::{DEFAULT_PROBE_TIMEOUT, envelope, run_probe, target_value};

pub const LUA_THEME: &str = include_str!("lua/theme.lua");

/// Request for a connection-scoped theme query without extra parameters.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ThemeCursorRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
}

fn connection_replaced(connection_id: &str) -> McpError {
    McpError::invalid_request(
        format!("connection '{connection_id}' was replaced while the theme query was running"),
        Some(json!({
            "error_type": "connection_replaced",
            "connection_id": connection_id,
            "suggested_action": "reconnect",
        })),
    )
}

fn ensure_generation(
    server: &NeovimMcpServer,
    connection_id: &str,
    generation: u64,
) -> Result<(), McpError> {
    if server.connection_generation(connection_id) == Some(generation) {
        Ok(())
    } else {
        Err(connection_replaced(connection_id))
    }
}

/// Inspect the active cursor in one read-only probe.
pub async fn inspect_cursor(
    server: &NeovimMcpServer,
    request: &ThemeCursorRequest,
) -> Result<Value, McpError> {
    let pinned = server.get_connection_pinned(&request.connection_id)?;
    let target = target_value(&request.connection_id, pinned.client.target().as_deref());
    let (data, warnings) = run_probe(
        pinned.client.as_ref(),
        LUA_THEME,
        &json!({ "op": "inspect_cursor" }),
        DEFAULT_PROBE_TIMEOUT,
    )
    .await?;
    ensure_generation(server, &request.connection_id, pinned.generation)?;
    Ok(envelope(target, data, warnings, None))
}
