use std::collections::HashMap;
use std::sync::Arc;

use rmcp::{
    ErrorData as McpError, RoleServer,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::*,
    schemars,
    service::RequestContext,
    tool, tool_router,
};
use tracing::instrument;

use super::collaboration::{
    GetContextRequest, GetLocationListRequest, GetQuickfixRequest, PublishFindingsRequest,
    ReviewMarksRequest, get_context, get_location_list, get_quickfix, publish_findings,
    review_marks,
};
use super::core::{ExpectedIdentity, NeovimMcpServer, connect_target, find_get_all_targets};
use super::lua_tools;
use crate::{
    logging::{connection_context_id, preview_text, request_context_id},
    neovim::{
        DocumentExpectation, DocumentIdentifier, NeovimClient, Position,
        selection::{self, SelectionCriteria},
        string_or_struct,
    },
};

/// Check if the given address looks like a Unix socket path that should not be used with connect_tcp
/// This helps users who mistakenly try to use Unix socket paths with the TCP connection tool.
fn is_unix_socket_path(address: &str) -> bool {
    // Common patterns for Unix socket paths:
    // - Absolute paths starting with / (e.g., /tmp/nvim.sock)
    // - Paths containing .sock extension
    // - Paths that look like typical socket file locations

    // Check if it's clearly a Unix socket path
    if address.starts_with('/') {
        // It's an absolute path - likely a Unix socket
        // But also check if it could be a legitimate path-style TCP address on Linux
        // Linux abstract socket addresses start with @

        // If it starts with / and doesn't contain : (which would indicate TCP host:port)
        // and it's not an IPv6 address, it's likely a Unix socket
        if !address.contains(':') && !address.starts_with("/[") {
            return true;
        }
    }

    // Check for common socket file extensions
    if address.ends_with(".sock") || address.contains("/nvim") && address.contains(".sock") {
        return true;
    }

    // Check for typical socket directory patterns
    if address.starts_with("/tmp/")
        || address.starts_with("/var/run/")
        || address.starts_with("/usr/local/")
    {
        // Further check: if no port number (no colon with digits), likely a socket
        if !address.matches(':').count() >= 2 {
            return true;
        }
    }

    false
}

/// Connect to Neovim instance via unix socket or TCP
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ConnectNvimRequest {
    /// target can be a unix socket path or a TCP address
    pub target: String,
    /// Optional identity to verify before this connection is bound
    #[serde(default)]
    pub expected: Option<ExpectedIdentity>,
}

/// New parameter struct for connection-aware requests
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ConnectionRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
}

/// Parameters for re-establishing a dropped binding
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ReconnectRequest {
    /// Connection ID whose binding should be re-established
    pub connection_id: String,
}

/// Optional filters for listing discovered instances
#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct ListInstancesRequest {
    /// Include instances from every project. Defaults to the current project.
    #[serde(default)]
    pub all: bool,
}

/// Criteria used to resolve exactly one instance
#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct InstanceSelector {
    /// Match the instance's reported process ID
    #[serde(default)]
    pub pid: Option<u64>,
    /// Match an exact address or one of its discovered aliases
    #[serde(default)]
    pub target: Option<String>,
    /// Match a project root or a subdirectory of it
    #[serde(default)]
    pub project: Option<String>,
    /// Require this file to be loaded in the instance; the file is never opened
    #[serde(default)]
    pub file: Option<String>,
}

impl From<&InstanceSelector> for SelectionCriteria {
    fn from(selector: &InstanceSelector) -> Self {
        Self {
            pid: selector.pid,
            target: selector.target.clone(),
            project: selector.project.clone(),
            file: selector.file.clone(),
        }
    }
}

/// Lua execution request
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ExecuteLuaRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Lua code to execute in Neovim
    pub code: String,
    /// Result format: `debug` (default, the Debug rendering of the RPC value)
    /// or `json`. JSON reports a type error for keys or binary values that
    /// cannot be represented.
    #[serde(default)]
    pub format: Option<String>,
    /// Give up waiting after this many milliseconds. A timeout does not mean
    /// the code stopped; it is never retried automatically.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Navigate to a specific position in the current buffer or open a file at a specific position
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct NavigateParams {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Document to navigate to
    // Supports both string and struct deserialization.
    // Compatible with Claude Code when using subscription.
    #[serde(deserialize_with = "string_or_struct")]
    pub document: DocumentIdentifier,
    /// Symbol position (zero-based)
    #[serde(flatten)]
    pub position: Position,
    /// Optional context the caller observed earlier; the target verifies it in
    /// the same call before moving, and refuses with `context_changed` when it
    /// no longer holds.
    #[serde(default)]
    pub expected: Option<DocumentExpectation>,
    /// Navigation mode: `switch` (default, legacy behavior that changes the
    /// current window) or `show` (reuses a code window or opens a split
    /// without changing input focus).
    #[serde(default)]
    pub mode: Option<String>,
    /// Window policy alias: `current` switches the current window, `reuse`
    /// behaves like mode `show`, and `split` forces a new split in show mode.
    #[serde(default)]
    pub window: Option<String>,
    /// Alias for mode `show` when true; mode `switch` when false
    #[serde(default)]
    pub preserve_focus: Option<bool>,
    /// Center the target line in the target window
    #[serde(default)]
    pub center: Option<bool>,
}

fn default_read_end() -> i64 {
    -1
}

/// Read document content by buffer ID or file path
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ReadDocumentRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Document to read
    #[serde(deserialize_with = "string_or_struct")]
    pub document: DocumentIdentifier,
    /// Start line index (0-based, inclusive)
    #[serde(default)]
    pub start: i64,
    /// End line index (0-based, exclusive). -1 means to the end of the document.
    #[serde(default = "default_read_end")]
    pub end: i64,
    /// Optional context the caller observed earlier; the target verifies it in
    /// the same call before reading, and refuses with `context_changed` when it
    /// no longer holds.
    #[serde(default)]
    pub expected: Option<DocumentExpectation>,
}

macro_rules! include_files {
    ($($key:ident),* $(,)?) => {{
        let mut map = HashMap::new();
        $(
            map.insert(stringify!($key), include_str!(concat!("../../docs/tools/", stringify!($key), ".md")));
        )*
        map
    }};
}

/// Map target-side read validation failures to parameter errors while
/// keeping the structured `context_changed` refusal.
fn read_document_error(error: crate::neovim::NeovimError) -> McpError {
    if let crate::neovim::NeovimError::Api(message) = &error {
        for (prefix, error_type) in [
            ("invalid_params:", "invalid_params"),
            ("invalid_buffer:", "invalid_buffer"),
        ] {
            if let Some(rest) = message.strip_prefix(prefix) {
                return McpError::invalid_params(
                    rest.trim_start().to_string(),
                    Some(serde_json::json!({ "error_type": error_type })),
                );
            }
        }
    }
    context_changed_error(error)
}

/// Map target-side navigation validation failures to parameter errors while
/// keeping the structured `context_changed` refusal.
fn navigation_error(error: crate::neovim::NeovimError) -> McpError {
    if let crate::neovim::NeovimError::Api(message) = &error {
        for (prefix, error_type) in [
            ("invalid_params:", "invalid_params"),
            ("invalid_target:", "invalid_target"),
        ] {
            if let Some(rest) = message.strip_prefix(prefix) {
                return McpError::invalid_params(
                    rest.trim_start().to_string(),
                    Some(serde_json::json!({ "error_type": error_type })),
                );
            }
        }
    }
    context_changed_error(error)
}

/// Map a target-side `context_changed` refusal to a re-selectable MCP error.
fn context_changed_error(error: crate::neovim::NeovimError) -> McpError {
    if let crate::neovim::NeovimError::Api(message) = &error
        && message.starts_with("context_changed:")
    {
        return McpError::invalid_request(
            format!(
                "The selected document changed before the operation ran ({message}); re-read it and choose again"
            ),
            Some(serde_json::json!({
                "error_type": "context_changed",
                "suggested_action": "re-read"
            })),
        );
    }
    error.into()
}

fn summarize_document(document: &DocumentIdentifier) -> String {
    match document {
        DocumentIdentifier::BufferId(buffer_id) => format!("buffer_id={buffer_id}"),
        DocumentIdentifier::ProjectRelativePath(path) => {
            format!(
                "project_relative_path={}",
                preview_text(&path.display().to_string(), 80)
            )
        }
        DocumentIdentifier::AbsolutePath(path) => {
            format!(
                "absolute_path={}",
                preview_text(&path.display().to_string(), 80)
            )
        }
    }
}

impl NeovimMcpServer {
    pub fn tool_descriptions() -> HashMap<&'static str, &'static str> {
        include_files! {
            get_targets,
            connect,
            read,
            list_instances,
            inspect_instance,
            resolve_instance,
            connection_status,
            reconnect,
        }
    }

    pub fn get_tool_extra_description(&self, name: &str) -> Option<String> {
        if name == "get_targets" {
            Some(self.get_connections_instruction())
        } else {
            None
        }
    }
}

#[tool_router]
impl NeovimMcpServer {
    #[tool]
    #[instrument(skip_all)]
    pub async fn get_targets(&self) -> Result<CallToolResult, McpError> {
        let targets = find_get_all_targets();
        tracing::debug!(
            context_id = "get_targets",
            "Found {} targets",
            targets.len()
        );
        if targets.is_empty() {
            return Err(McpError::invalid_request(
                "No Neovim targets found".to_string(),
                None,
            ));
        }

        Ok(CallToolResult::success(vec![Content::json(targets)?]))
    }

    #[tool(
        description = "List discovered Neovim instances from plugin, native runtime and explicit addresses"
    )]
    #[instrument(skip_all)]
    pub async fn list_instances(
        &self,
        Parameters(ListInstancesRequest { all }): Parameters<ListInstancesRequest>,
    ) -> Result<CallToolResult, McpError> {
        let list = selection::list_instances(all).await;
        Ok(CallToolResult::success(vec![Content::json(list)?]))
    }

    #[tool(
        description = "Inspect one verified instance: identity, project, loaded buffers and probe capabilities"
    )]
    #[instrument(skip_all)]
    pub async fn inspect_instance(
        &self,
        Parameters(selector): Parameters<InstanceSelector>,
    ) -> Result<CallToolResult, McpError> {
        let criteria = SelectionCriteria::from(&selector);
        if criteria.is_empty() {
            return Err(McpError::invalid_params(
                "inspect_instance needs at least one of pid, target, project or file",
                None,
            ));
        }
        let report = selection::resolve_instances(&criteria, false).await;
        match report.resolution {
            selection::SelectionResolution::Unique(facts) => {
                let (buffers, buffer_warning) =
                    selection::buffer_summary(&facts.instance.target).await;
                let mut warnings = report.warnings;
                let buffers_readable = buffer_warning.is_none();
                if let Some(warning) = buffer_warning {
                    warnings.push(warning);
                }
                Ok(CallToolResult::success(vec![Content::json(
                    serde_json::json!({
                        "status": "unique",
                        "instance": facts.instance,
                        "buffers": buffers,
                        "capabilities": {
                            "read_only_probe": true,
                            "loaded_buffers": buffers_readable,
                        },
                        "warnings": warnings,
                        "complete": report.complete,
                    }),
                )?]))
            }
            selection::SelectionResolution::Ambiguous(candidates) => Err(McpError::invalid_params(
                "instance selection is ambiguous; choose one candidate",
                Some(serde_json::json!({
                    "status": "ambiguous",
                    "candidates": candidates,
                    "warnings": report.warnings,
                })),
            )),
            selection::SelectionResolution::NotFound { reason } => Err(McpError::invalid_params(
                reason,
                Some(serde_json::json!({
                    "status": "not_found",
                    "warnings": report.warnings,
                    "complete": report.complete,
                })),
            )),
        }
    }

    #[tool(
        description = "Resolve exactly one discovered instance without connecting; returns candidates when ambiguous"
    )]
    #[instrument(skip_all)]
    pub async fn resolve_instance(
        &self,
        Parameters(selector): Parameters<InstanceSelector>,
    ) -> Result<CallToolResult, McpError> {
        let criteria = SelectionCriteria::from(&selector);
        if criteria.is_empty() {
            return Err(McpError::invalid_params(
                "resolve_instance needs at least one of pid, target, project or file",
                None,
            ));
        }
        let report = selection::resolve_instances(&criteria, false).await;
        match report.resolution {
            selection::SelectionResolution::Unique(facts) => {
                Ok(CallToolResult::success(vec![Content::json(
                    serde_json::json!({
                        "status": "unique",
                        "instance": facts.instance,
                        "warnings": report.warnings,
                        "complete": report.complete,
                    }),
                )?]))
            }
            selection::SelectionResolution::Ambiguous(candidates) => Err(McpError::invalid_params(
                "instance selection is ambiguous; choose one candidate",
                Some(serde_json::json!({
                    "status": "ambiguous",
                    "candidates": candidates,
                    "warnings": report.warnings,
                })),
            )),
            selection::SelectionResolution::NotFound { reason } => Err(McpError::invalid_params(
                reason,
                Some(serde_json::json!({
                    "status": "not_found",
                    "warnings": report.warnings,
                    "complete": report.complete,
                })),
            )),
        }
    }

    #[tool(
        description = "Report this session's bindings: generation, state, identity and last probe time"
    )]
    #[instrument(skip_all)]
    pub async fn connection_status(&self) -> Result<CallToolResult, McpError> {
        let connections = self.refresh_connection_liveness().await;
        let count = connections.len();
        Ok(CallToolResult::success(vec![Content::json(
            serde_json::json!({
                "connections": connections,
                "count": count,
            }),
        )?]))
    }

    #[tool]
    #[instrument(skip_all)]
    pub async fn connect(
        &self,
        Parameters(ConnectNvimRequest {
            target: path,
            expected,
        }): Parameters<ConnectNvimRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = request_context_id(&ctx, "connect");
        let connection_id = self.generate_shorter_connection_id(&path);
        tracing::debug!(context_id = %context_id, "Connecting to: {}", preview_text(&path, 120));

        // Serialize installs per target and connect the new channel before
        // tearing down the old one, so a failed dial keeps the old connection.
        let connect_lock = self.connect_lock(&path);
        let _guard = connect_lock.lock().await;
        let old_connection = self
            .connection_snapshot(&connection_id)
            .map(|snap| (snap.client, snap.generation));

        // Dispatch to the path or TCP transport based on the target string.
        let client = connect_target(&path).await?;

        self.setup_new_client(&connection_id, client, expected.as_ref(), &ctx)
            .await?;

        if let Some((old_client, old_generation)) = old_connection {
            self.subscriptions
                .cleanup_connection(&connection_id, Some(old_generation), Some(&old_client))
                .await;
            self.stop_traces_on_client(&connection_id, old_client.as_ref())
                .await;
            let _ = old_client.disconnect().await;
        }

        tracing::debug!(context_id = %context_id, "Connected successfully");

        Ok(CallToolResult::success(vec![Content::json(
            serde_json::json!({
                "connection_id": connection_id,
                "status": "connected",
            }),
        )?]))
    }

    #[tool(description = "Connect via TCP address")]
    #[instrument(skip_all)]
    pub async fn connect_tcp(
        &self,
        Parameters(ConnectNvimRequest {
            target: address,
            expected,
        }): Parameters<ConnectNvimRequest>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = request_context_id(&ctx, "connect_tcp");
        let connection_id = self.generate_shorter_connection_id(&address);
        tracing::debug!(context_id = %context_id, "Connecting via TCP to: {}", preview_text(&address, 120));

        // Check if the address looks like a Unix socket path (common misuse)
        if is_unix_socket_path(&address) {
            tracing::warn!(
                context_id = %context_id,
                "Received Unix socket path for TCP connection: {}",
                preview_text(&address, 120)
            );
            return Err(McpError::invalid_params(
                format!(
                    "The address '{}' appears to be a Unix socket path. \
                     Please use the 'connect' tool instead of 'connect_tcp' for Unix socket connections.",
                    address
                ),
                Some(serde_json::json!({
                    "address": address,
                    "suggested_tool": "connect",
                    "reason": "Unix socket paths should use the 'connect' tool"
                })),
            ));
        }

        // Serialize installs per target and connect the new channel before
        // tearing down the old one, so a failed dial keeps the old connection.
        let connect_lock = self.connect_lock(&address);
        let _guard = connect_lock.lock().await;
        let old_connection = self
            .connection_snapshot(&connection_id)
            .map(|snap| (snap.client, snap.generation));

        let mut client = NeovimClient::default();
        client.connect_tcp(&address).await?;

        self.setup_new_client(&connection_id, Arc::new(client), expected.as_ref(), &ctx)
            .await?;

        if let Some((old_client, old_generation)) = old_connection {
            self.subscriptions
                .cleanup_connection(&connection_id, Some(old_generation), Some(&old_client))
                .await;
            self.stop_traces_on_client(&connection_id, old_client.as_ref())
                .await;
            let _ = old_client.disconnect().await;
        }

        tracing::debug!(context_id = %context_id, "TCP connection successful");

        Ok(CallToolResult::success(vec![Content::json(
            serde_json::json!({
                "connection_id": connection_id,
                "status": "connected",
            }),
        )?]))
    }

    #[tool(description = "Disconnect from Neovim instance")]
    #[instrument(skip_all)]
    pub async fn disconnect(
        &self,
        Parameters(ConnectionRequest { connection_id }): Parameters<ConnectionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = connection_context_id(&connection_id, "disconnect");
        // Verify connection exists first and pin its generation so a
        // concurrent reconnect cannot have its record removed by this call.
        let (client, target, generation) = match self.get_connection(&connection_id) {
            Ok(client) => {
                let target = client.target().unwrap_or_else(|| "Unknown".to_string());
                let generation = self.connection_generation(&connection_id).ok_or_else(|| {
                    McpError::invalid_request(
                        format!("No Neovim connection found for ID: {connection_id}"),
                        Some(serde_json::json!({
                            "connection_id": connection_id,
                            "error_type": "unknown_connection"
                        })),
                    )
                })?;
                (client, target, generation)
            }
            Err(error)
                if error
                    .data
                    .as_ref()
                    .and_then(|data| data.get("error_type"))
                    .and_then(|value| value.as_str())
                    == Some("stale_connection") =>
            {
                // Explicit cleanup of an already-removed stale binding clears
                // the hint instead of leaving it recoverable forever.
                let stale = self.clear_stale_connection(&connection_id);
                self.clear_recovery_state(&connection_id);
                let target = stale
                    .as_ref()
                    .and_then(|info| info.target.clone())
                    .unwrap_or_else(|| "Unknown".to_string());
                return Ok(CallToolResult::success(vec![Content::json(
                    serde_json::json!({
                        "connection_id": connection_id,
                        "target": target,
                        "generation": stale.map(|info| info.generation),
                        "status": "disconnected",
                        "stale": true
                    }),
                )?]));
            }
            Err(error) => return Err(error),
        };
        tracing::debug!(context_id = %context_id, "Disconnecting from: {}", preview_text(&target, 120));

        // Traces of this connection end with it in every session; snapshots
        // stay comparable.
        self.stop_traces_on_client(&connection_id, client.as_ref())
            .await;

        // Remove the connection only if it is still the record we inspected.
        if let Some(record) = self.remove_connection_if(&connection_id, generation) {
            self.subscriptions
                .cleanup_connection(&connection_id, Some(generation), Some(&record.client))
                .await;
            self.clear_recovery_state(&connection_id);
            if let Err(e) = record.client.disconnect().await {
                return Err(McpError::internal_error(
                    format!("Failed to disconnect: {e}"),
                    None,
                ));
            }
            tracing::debug!(context_id = %context_id, "Disconnected successfully");
            Ok(CallToolResult::success(vec![Content::json(
                serde_json::json!({
                    "connection_id": connection_id,
                    "target": target,
                    "status": "disconnected",
                }),
            )?]))
        } else {
            Err(McpError::invalid_request(
                format!(
                    "Neovim connection for ID '{connection_id}' was replaced during disconnect; it was left untouched"
                ),
                None,
            ))
        }
    }

    #[tool(
        description = "Re-establish a dropped binding to the original instance by verified identity"
    )]
    #[instrument(skip_all)]
    pub async fn reconnect(
        &self,
        Parameters(ReconnectRequest { connection_id }): Parameters<ReconnectRequest>,
    ) -> Result<CallToolResult, McpError> {
        let report = self.reconnect_connection(&connection_id).await?;
        Ok(CallToolResult::success(vec![Content::json(report)?]))
    }

    #[tool(description = "List all open buffers")]
    #[instrument(skip_all)]
    pub async fn list_buffers(
        &self,
        Parameters(ConnectionRequest { connection_id }): Parameters<ConnectionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = connection_context_id(&connection_id, "list_buffers");
        let client = self.get_connection_pinned(&connection_id)?.client;
        let buffers = client.get_buffers().await?;
        tracing::debug!(context_id = %context_id, "Listed {} buffers", buffers.len());
        Ok(CallToolResult::success(vec![Content::json(buffers)?]))
    }

    #[tool(
        name = "read",
        description = "Read document content with universal document identification; start/end are 0-based and end is exclusive, -1 means end of document, invalid ranges return parameter errors with the range and line count"
    )]
    #[instrument(skip_all)]
    pub async fn read_document_tool(
        &self,
        Parameters(ReadDocumentRequest {
            connection_id,
            document,
            start,
            end,
            expected,
        }): Parameters<ReadDocumentRequest>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = connection_context_id(&connection_id, "read");
        let client = self.get_connection_pinned(&connection_id)?.client;
        let content = client
            .read_document_checked(document, start, end, expected)
            .await
            .map_err(read_document_error)?;
        tracing::debug!(context_id = %context_id, "Read document: {} bytes", content.len());
        Ok(CallToolResult::success(vec![Content::text(content)]))
    }

    #[tool(description = "Execute Lua code")]
    #[instrument(skip_all)]
    pub async fn exec_lua(
        &self,
        Parameters(ExecuteLuaRequest {
            connection_id,
            code,
            format,
            timeout_ms,
        }): Parameters<ExecuteLuaRequest>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = connection_context_id(&connection_id, "exec_lua");
        let format = format.as_deref().unwrap_or("debug");
        if !matches!(format, "debug" | "json") {
            return Err(McpError::invalid_params(
                format!("unknown format '{format}'; use 'debug' or 'json'"),
                None,
            ));
        }
        let client = self.get_connection_pinned(&connection_id)?.client;
        let result = match timeout_ms {
            Some(ms) => {
                client
                    .execute_lua_bounded(&code, Vec::new(), std::time::Duration::from_millis(ms))
                    .await?
            }
            None => client.execute_lua(&code).await?,
        };
        crate::server::debug::recording::drain_for_exec_lua(self, &connection_id, &client).await;
        tracing::debug!(context_id = %context_id, "Lua executed successfully");

        let payload = if format == "json" {
            let json_result = lua_tools::convert_nvim_value_to_json(result).map_err(|e| {
                McpError::from(crate::neovim::NeovimError::Conversion(e.to_string()))
            })?;
            serde_json::json!({ "result": json_result })
        } else {
            serde_json::json!({ "result": format!("{:?}", result) })
        };
        Ok(CallToolResult::success(vec![Content::json(payload)?]))
    }

    #[tool(
        description = "Get the current cursor position: buffer id, buffer name, window id, and zero-based row/col index"
    )]
    #[instrument(skip_all)]
    pub async fn cursor_position(
        &self,
        Parameters(ConnectionRequest { connection_id }): Parameters<ConnectionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = connection_context_id(&connection_id, "cursor_position");
        let client = self.get_connection_pinned(&connection_id)?.client;
        let lua_code = include_str!("./lua/cursor_position.lua");
        let result = client.execute_lua(lua_code).await?;

        // Convert nvim Value to serde_json::Value for serialization
        let json_result = lua_tools::convert_nvim_value_to_json(result).map_err(|e| {
            McpError::internal_error(
                format!("Failed to convert cursor position result to JSON: {}", e),
                None,
            )
        })?;
        tracing::debug!(context_id = %context_id, "Cursor position retrieved");

        Ok(CallToolResult::success(vec![Content::json(json_result)?]))
    }

    #[tool(
        description = "List, jump to, or clear opt-in review marks (added/changed/deleted diffs and explicit findings) managed in a dedicated namespace by batch; jumps reuse the focus-preserving navigation mode"
    )]
    #[instrument(skip_all)]
    pub async fn review_marks(
        &self,
        Parameters(request): Parameters<ReviewMarksRequest>,
    ) -> Result<CallToolResult, McpError> {
        let connection_id = request.connection_id.clone();
        let client = self.get_connection_pinned(&connection_id)?.client;
        let result = review_marks(client.as_ref(), request).await?;
        Ok(CallToolResult::success(vec![Content::json(result)?]))
    }

    #[tool(
        description = "Get a versioned single-call snapshot of the current buffer, cursor, active selection, modified state, diagnostics summary and semantic scope chain; returns bounded live text only when include_text is true"
    )]
    #[instrument(skip_all)]
    pub async fn get_context(
        &self,
        Parameters(request): Parameters<GetContextRequest>,
    ) -> Result<CallToolResult, McpError> {
        let connection_id = request.connection_id.clone();
        let client = self.get_connection_pinned(&connection_id)?.client;
        let result = get_context(client.as_ref(), request).await?;
        Ok(CallToolResult::success(vec![Content::json(result)?]))
    }

    #[tool(
        description = "Read the current or a specific Quickfix list with list ID, version, title, current index, pagination and invalid entries; line is zero-based and character is a UTF-8 byte column when unambiguous, while native lnum/col/vcol are preserved"
    )]
    #[instrument(skip_all)]
    pub async fn get_quickfix(
        &self,
        Parameters(request): Parameters<GetQuickfixRequest>,
    ) -> Result<CallToolResult, McpError> {
        let connection_id = request.connection_id.clone();
        let client = self.get_connection_pinned(&connection_id)?.client;
        let result = get_quickfix(client.as_ref(), request).await?;
        Ok(CallToolResult::success(vec![Content::json(result)?]))
    }

    #[tool(
        description = "Read a specific window's location list with list ID, version, title, current index, pagination and invalid entries; window defaults to the current window"
    )]
    #[instrument(skip_all)]
    pub async fn get_location_list(
        &self,
        Parameters(request): Parameters<GetLocationListRequest>,
    ) -> Result<CallToolResult, McpError> {
        let connection_id = request.connection_id.clone();
        let client = self.get_connection_pinned(&connection_id)?.client;
        let result = get_location_list(client.as_ref(), request).await?;
        Ok(CallToolResult::success(vec![Content::json(result)?]))
    }

    #[tool(
        description = "Publish a batch of findings as a new Quickfix or location list after validating every path, expected version and range; does not open a window and keeps the previous list in native history"
    )]
    #[instrument(skip_all)]
    pub async fn publish_findings(
        &self,
        Parameters(request): Parameters<PublishFindingsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let connection_id = request.connection_id.clone();
        let target_quickfix = request
            .target
            .as_deref()
            .is_none_or(|target| target == "quickfix");
        let client = self.get_connection_pinned(&connection_id)?.client;
        let result = publish_findings(client.as_ref(), request).await?;
        if target_quickfix {
            self.subscriptions.notify_kind(
                &connection_id,
                crate::server::subscriptions::ResourceKind::Quickfix,
            );
        }
        Ok(CallToolResult::success(vec![Content::json(result)?]))
    }

    #[tool(
        description = "Navigate to a specific position in the current buffer or open a file at a specific position"
    )]
    #[instrument(skip_all)]
    pub async fn navigate(
        &self,
        Parameters(NavigateParams {
            connection_id,
            document,
            position,
            expected,
            mode,
            window,
            preserve_focus,
            center,
        }): Parameters<NavigateParams>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = connection_context_id(&connection_id, "navigate");
        let mode = mode.as_deref();
        if let Some(mode) = mode
            && !matches!(mode, "switch" | "show" | "focus" | "preserve")
        {
            return Err(McpError::invalid_params(
                format!("unknown navigation mode '{mode}'; use 'switch' or 'show'"),
                None,
            ));
        }
        let window = window.as_deref();
        if let Some(window) = window
            && !matches!(window, "current" | "reuse" | "smart" | "auto" | "split")
        {
            return Err(McpError::invalid_params(
                format!(
                    "unknown window policy '{window}'; use 'current', 'reuse', 'smart', 'auto' or 'split'"
                ),
                None,
            ));
        }
        let show = match preserve_focus {
            Some(true) => true,
            Some(false) => false,
            None => {
                matches!(mode, Some("show" | "focus" | "preserve"))
                    || matches!(window, Some("reuse" | "smart" | "auto" | "split"))
            }
        };
        if preserve_focus == Some(true)
            && mode.is_some_and(|value| !matches!(value, "switch" | "show" | "focus" | "preserve"))
        {
            return Err(McpError::invalid_params(
                "preserve_focus conflicts with the requested navigation mode",
                None,
            ));
        }
        let options = crate::neovim::NavigateOptions {
            mode: Some(if show { "show" } else { "switch" }.to_string()),
            force_split: window == Some("split"),
            center: center.unwrap_or(false),
        };
        tracing::debug!(context_id = %context_id, "Navigating to {} at line {}, char {} (mode: {:?})",
            summarize_document(&document), position.line, position.character, options.mode);
        let client = self.get_connection_pinned(&connection_id)?.client;
        let result = client
            .navigate_with_options(document, position, expected, options)
            .await
            .map_err(navigation_error)?;
        tracing::debug!(context_id = %context_id, "Navigation complete: {}", preview_text(&result.path, 120));
        Ok(CallToolResult::success(vec![Content::json(result)?]))
    }
}

/// Build tool router for NeovimMcpServer
pub fn build_tool_router() -> ToolRouter<NeovimMcpServer> {
    let mut router = NeovimMcpServer::tool_router();
    router.merge(crate::server::debug::tools::build_debug_tool_router());
    router
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skills_only_name_existing_tools_and_parameters() {
        use std::collections::HashSet;
        let router = build_tool_router();
        let mut tool_names = HashSet::new();
        let mut parameters = HashSet::new();
        for tool in router.list_all() {
            tool_names.insert(tool.name.to_string());
            let schema = serde_json::Value::Object((*tool.input_schema).clone());
            if let Some(properties) = schema.get("properties").and_then(|value| value.as_object()) {
                for key in properties.keys() {
                    parameters.insert(key.clone());
                }
            }
        }
        let allowed: HashSet<&str> = [
            "connection_id",
            "buffer_id",
            "target",
            "data",
            "page",
            "warnings",
            "error_type",
            "suggested_action",
            "stale_connection",
            "unknown_connection",
            "self_ms",
            "self_total_ms",
            "scripts_executed",
            "setup_applied",
            "reconnect",
            "source",
            "observed",
            "inferred",
            "unknown",
            "counts",
            "pass",
            "fail",
            "error",
            "skip",
            "total",
            "failures",
            "failure_names",
            "report_path",
            "exit_code",
            "timed_out",
            "parsed",
            "runner",
            "auto",
            "plenary",
            "mini",
            "lua",
            "step",
            "steps",
            "run",
            "type",
            "open",
            "command",
            "trigger",
            "wait",
            "query",
            "assert",
            "reload",
            "keys",
            "tests",
            "screen",
            "lua_step",
            "mode",
            "input",
            "normal",
            "insert",
            "sent",
            "reloaded",
            "skipped",
            "errors",
            "plugin_source",
            "link",
            "copy",
            "isolation_not_guaranteed",
            "network_allowed",
            "network_boundary",
            "data_sources",
            "plugins",
            "detected",
            "missing",
            "ttl_ms",
            "remaining_ms",
            "expired",
            "allow_network",
            "seed_data_from",
            "data_dirs",
            "confirm_trusted",
            "trust_digest",
            "executes_user_code",
            "private_root",
            "experiment_id",
            "pid",
            "residual_pid",
            "cleanup",
            "process_reaped",
            "directory_removed",
            "log_tail",
            "stage",
            "entry",
            "risks",
            "relative",
            "anchor",
            "row",
            "col",
            "border",
            "first_line",
            "lines",
            "mode_contains_ic",
            "complete_mode",
            "item_count",
            "items",
            "word",
            "abbr",
            "menu",
            "kind",
            "info",
            "selected",
            "pum_visible",
            "extmarks",
            "ns_id",
            "id",
            "has_virt_text",
            "virt_text",
            "virt_text_pos",
            "priority",
            "hl_group",
            "virt_lines",
            "expression",
            "str",
            "width",
            "highlight_count",
            "verdict",
            "completed",
            "failed_index",
            "actual",
            "expected",
            "value",
            "path",
            "op",
            "message",
            "eq",
            "ne",
            "gt",
            "ge",
            "lt",
            "le",
            "contains",
            "truthy",
            "falsy",
            "exists",
            "page.next_cursor",
            "cursor",
            "limit",
            "returned",
            "next_cursor",
            "truncated_record",
            "data.page.cursor",
            "page.returned",
            "page.total",
            "runtimepath",
            "init.lua",
            "lazy",
            "lazy-lock.json",
            "window",
            "complete",
            "statusline",
            "probe",
            "params",
            "params.expression",
            "text",
            "lua/plenary/busted.lua",
            "lua/mini/test.lua",
            "runner_missing",
            "nvim_input",
            "normal!",
            "plugin/",
            "after/plugin/",
            "package.loaded",
            "require",
            "setup()",
            "nvim_win_get_config",
            "complete_info",
            "nvim_buf_get_extmarks",
            "nvim_ui_attach",
            "grid_line",
            "get_targets",
            "connect",
            "connect_tcp",
            "exec_lua",
            "debug_get_environment",
            "debug_get_messages",
            "debug_inspect_option",
            "debug_inspect_keymap",
            "debug_inspect_autocmd",
            "debug_inspect_command",
            "debug_inspect_runtime",
            "debug_inspect_plugin",
            "debug_inspect_lsp",
            "debug_inspect_treesitter",
            "debug_inspect_highlight",
            "debug_sandbox",
            "debug_reproduce_issue",
            "debug_run_tests",
            "debug_snapshot",
            "debug_profile",
            "debug_check_health",
            "debug_bisect_plugins",
            "debug_ui",
            "unified",
            "diff",
            "session_id",
            "removed",
            "added",
            "changed",
            "uncomparable",
            "error",
            "user_config",
            "minimal",
            "clean",
            "bisect",
            "references/connection-safety.md",
            "nvim-config-fix",
            "nvim-plugin-dev",
            "nvim-performance",
            "nvim-lsp-debug",
            "nvim-context",
            "nvim-debug",
            "nvim-mcp",
            "generate-safe-nvim-lua",
            "rewrite-unsafe-nvim-lua",
            "nvim-connections://",
            "nvim-tools://",
            "nvim-instances://",
            "nvim-session://",
            "nvim-buffers://",
            "nvim-diagnostics://",
            "nvim-quickfix://",
            "nvim-selection://",
            "vim.fn.serverstart()",
            "readonly_query",
            "capability_probe",
            "buffer_read",
            "filesystem_query",
            "ui_annotation",
            "buffer_edit",
            "command_exec",
            "get_version",
            "get_current_buf",
            "get_current_win",
            "get_current_file",
            "get_cursor",
            "get_buf_lines",
            "list_bufs",
            "get_stdpath",
            "probe_capabilities",
            "set_extmark_virt_text",
            "lint_passed",
            "blocked_patterns",
            "requires_confirmation",
            "original_issues",
            "intent_class",
            "preflight",
            "fill_template",
            "need_probe",
            "rejected",
            "probe_first",
            "template_only",
            "direct_rewrite",
            "direct",
            "lint dependency missing",
            "nvim_buf_get_lines",
            "nvim_get_current_buf",
            "nvim_get_current_win",
            "vim.cmd",
            "vim.fn.stdpath",
            "os.execute",
            "stdpath",
            "pytest",
            "return",
            "code",
            "why",
            "template",
            "risk",
            "status",
            "mode",
            "direct_rewrite",
            "nvim_buf_set_virtual_text",
            "set_extmark_virt_text",
            "virt_text",
            "extmark",
            "hl_group",
            "user_data",
            "nl",
            "get_stdpath",
            "vim.api",
            "vim.fn",
            "buf_get_lines",
            "get_current_file",
            "get_cursor",
            "list_bufs",
            "probe_capabilities",
            "get_version",
            "get_current_buf",
            "nvim_buf_get_name",
            "nvim_buf_set_extmark",
            "nvim_win_get_cursor",
            "nvim_buf_line_count",
            "nvim_list_bufs",
            "version()",
            "stdpath('config')",
            "callbacks_by_plugin",
            "sandbox_start_failed",
            "confirmation_required",
            "plugins.missing",
            "plugins.detected",
            "plugins.warnings",
            "plugins.conflicts",
            "plan.trust_digest",
            "lazy/",
            "preflight.requires_confirmation",
            "templates.json",
            "preflight.warnings",
            "lint_rules.py",
            "lua_string_literal",
            "require(...)",
            "io.popen(...)",
            "os.execute(...)",
            "package.loadlib(...)",
            "dofile(...)",
            "loadstring(...)",
            "vim.api.nvim_command(...)",
            "vim.cmd(...)",
            "vim.api.nvim_buf_set_virtual_text",
            "startup.by_plugin",
            "bisect.status",
            "start_line",
            "start_col",
            "end_line",
            "end_col",
            "changedtick",
            "context_changed",
            "columns_known",
            "preflight.blocked_patterns",
            "references/symptoms.md",
            "references/exploration.md",
            "references/ui-testing.md",
            "references/mini-test.md",
            "references/regression.md",
            "templates/",
            "references/ui-automation.md",
            "references/live-debug.md",
            "references/lua-runtime-debug.md",
            "refresh_basis",
            "capabilities.supports",
            "region_boundary",
            "wide_char_boundary",
            "source_lost",
            "text_at",
            "has_evidence",
            "frame_id",
            "position",
            "excerpt",
            "elapsed_ms",
            "backend",
            "region",
            "pattern",
            "columns_source",
            "unsupported_capability",
            "scope",
            "project_dir",
            "case_id",
            "line",
            "run_id",
            "complete",
            "reason",
            "incomplete_reasons",
            "skips",
            "notes",
            "cases",
            "exit_code_conflict",
            "runner_invalid",
            "mini.test",
            "page.cursor",
            "cleanup.process_reaped",
            "cleanup.directory_removed",
            "focus_preserved",
            "reused_window",
            "created_window",
            "window_id",
            "invalid_params",
            "invalid_target",
            "list_changed",
            "list_not_found",
            "window_changed",
            "invalid_window",
            "invalid_finding",
            "current_index",
            "invalid_entries",
            "invalid_count",
            "opened_window",
            "history_warning",
            "jumpable",
            "list_type",
            "list_id",
            "context",
            "items",
            "findings",
            "target",
            "message",
            "severity",
            "source",
            "title",
            "selection_mode",
            "selection.active",
            "range_known",
            "truncated_lines",
            "truncated_bytes",
            "contiguous",
            "get_context",
            "include_text",
            "max_lines",
            "max_bytes",
            "apply_patch",
            "delete_not_supported",
            "path_outside_project",
            "temporary_artifact",
            "review_batch_id",
            "mark_id",
            "end_character",
            "debug_ui",
            "screen_wait",
            "screen_diff",
            "screen_assert",
            "observe_terminal",
            "terminal_input",
            "read_image",
            "recover",
            "capture",
            "ui_backend",
            "nvim-mcp.ui",
            "floats",
            "observe",
            "input",
            "detach",
            "revoke",
            "request",
            "attach",
            "text_present",
            "text_absent",
            "next_refresh",
            "changed",
            "idle",
            "auto_retry",
            "plugin_missing",
            "resync_required",
            "uncertain",
            "terminal_resize",
            "image_id",
            "control_key",
            "key_mode",
            "wait",
            "diff",
            "assert",
            "summary",
            "list_orphans",
            "cleanup_orphan",
            "orphan_cleanup_failed",
            "orphan_candidate_rejected",
            "service_alive",
            "child_alive",
            "invalid_record",
            "unknown_record_version",
            "missing_record",
            "symlink",
            "mount_boundary",
            "record_incomplete",
            "stale_candidate",
            "permission_denied",
            "digest_expired",
            "unknown_candidate",
            "debug_session",
            "debug_breakpoint",
            "debug_stack",
            "step_events",
            "candidate_assertions",
            "auto_executable",
            "draft_hash",
            "config_digest",
            "trust_digest",
            "draft_gaps_blocked",
            "confirmation_required",
            "configuration_changed",
            "draft_changed",
            "calls",
            "variables",
            "hook_conflict",
            "hook_replaced",
            "source_changed",
            "unauthorized_variable",
            "denied_variable",
            "hit_evicted",
            "invalid_ref",
            "jit.flush",
            "plugin_incompatible",
            "collector_install_failed",
            "collector_invalid_receipt",
            "target_queue_overflow",
            "ui_evidence",
            "authorization_expired",
            "session_closed",
            "draft_not_found",
            "draft_invalidated",
            "path_outside_scope",
            "restricted_reason",
        ]
        .into_iter()
        .collect();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
        for entry in std::fs::read_dir(&root).expect("read skills dir") {
            let entry = entry.expect("skill entry");
            let path = entry.path();
            if !path.is_dir() || entry.file_name() == "shared" {
                continue;
            }
            let skill_md = path.join("SKILL.md");
            let contents = std::fs::read_to_string(&skill_md).expect("read SKILL.md");
            let files = vec![("SKILL.md".to_string(), contents)];
            for (relative, contents) in files {
                let mut rest = contents.as_str();
                while let Some(start) = rest.find('`') {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find('`') else { break };
                    let token = &after[..end];
                    rest = &after[end + 1..];
                    if tool_names.contains(token) {
                        continue;
                    }
                    if !token.chars().all(|c| {
                        c.is_ascii_alphanumeric()
                            || matches!(c, '_' | '.' | '-' | '!' | '/' | '(' | ')' | ':')
                    }) {
                        continue;
                    }
                    let looks_like_identifier =
                        token.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                            && (token.contains('_')
                                || token.contains('.')
                                || token.ends_with(".lua")
                                || token.ends_with('/')
                                || token.ends_with("()"))
                            && !token.contains(' ');
                    if looks_like_identifier
                        && !allowed.contains(token)
                        && !parameters.contains(token)
                    {
                        panic!(
                            "{} names unknown identifier `{token}` in {}",
                            entry.file_name().to_string_lossy(),
                            relative
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_every_static_tool_is_documented() {
        let docs = include_str!("../../docs/tools.md");
        let tools = build_tool_router().list_all();
        assert!(!tools.is_empty());
        for tool in tools {
            let name = tool.name.as_ref();
            assert!(
                docs.contains(name),
                "built-in tool '{name}' is missing from docs/tools.md"
            );
        }
    }

    #[test]
    fn debug_docs_parameters_and_limits_match_schema() {
        use std::collections::HashSet;
        fn collect(
            value: &serde_json::Value,
            props: &mut HashSet<String>,
            enums: &mut HashSet<String>,
        ) {
            match value {
                serde_json::Value::Object(map) => {
                    if let Some(serde_json::Value::Object(properties)) = map.get("properties") {
                        for (key, item) in properties {
                            props.insert(key.clone());
                            collect(item, props, enums);
                        }
                    }
                    if let Some(serde_json::Value::Array(values)) = map.get("enum") {
                        for item in values {
                            if let Some(text) = item.as_str() {
                                enums.insert(text.to_string());
                            }
                        }
                    }
                    if let Some(text) = map.get("const").and_then(|value| value.as_str()) {
                        enums.insert(text.to_string());
                    }
                    for (key, item) in map {
                        if key != "properties" && key != "enum" {
                            collect(item, props, enums);
                        }
                    }
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        collect(item, props, enums);
                    }
                }
                _ => {}
            }
        }
        let router = build_tool_router();
        let mut props = HashSet::new();
        let mut enums = HashSet::new();
        for tool in router.list_all() {
            let schema = serde_json::Value::Object((*tool.input_schema).clone());
            collect(&schema, &mut props, &mut enums);
        }
        let docs = include_str!("../../docs/tools.md");
        let mut in_parameters = false;
        let mut checked = 0usize;
        for line in docs.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- Parameters:") {
                in_parameters = true;
            } else if in_parameters
                && (trimmed.is_empty()
                    || trimmed.starts_with("- ")
                    || trimmed.starts_with("###")
                    || trimmed.starts_with("####"))
            {
                in_parameters = false;
                continue;
            }
            if !in_parameters {
                continue;
            }
            let mut rest = line;
            while let Some(start) = rest.find('`') {
                let after = &rest[start + 1..];
                let Some(end) = after.find('`') else { break };
                let token = &after[..end];
                rest = &after[end + 1..];
                if token.contains(' ')
                    || token.chars().all(|c| c.is_ascii_digit())
                    || token.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                {
                    continue;
                }
                if token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                {
                    checked += 1;
                    let documented_values = matches!(token, "startup" | "callbacks" | "lua");
                    assert!(
                        props.contains(token) || enums.contains(token) || documented_values,
                        "docs/tools.md parameter `{token}` is not in any tool schema"
                    );
                }
            }
        }
        assert!(
            checked >= 50,
            "too few documented parameters checked: {checked}"
        );

        use crate::server::debug::sandbox::{
            DEFAULT_SANDBOX_TTL_MS, DEFAULT_STARTUP_TIMEOUT, MAX_STARTUP_TIMEOUT,
        };
        use crate::server::debug::tests::{DEFAULT_TEST_TIMEOUT_MS, MAX_TEST_TIMEOUT_MS};
        use crate::server::debug::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE, MAX_RESPONSE_BYTES};
        assert_eq!(DEFAULT_STARTUP_TIMEOUT.as_millis(), 60_000);
        assert_eq!(MAX_STARTUP_TIMEOUT.as_millis(), 180_000);
        assert_eq!(DEFAULT_TEST_TIMEOUT_MS, 120_000);
        assert_eq!(MAX_TEST_TIMEOUT_MS, 600_000);
        assert_eq!(DEFAULT_SANDBOX_TTL_MS, 900_000);
        assert_eq!(MAX_RESPONSE_BYTES, 64 * 1024);
        assert_eq!(DEFAULT_PAGE_SIZE, 50);
        assert_eq!(MAX_PAGE_SIZE, 200);
        for number in [
            "60000",
            "180000",
            "120000",
            "600000",
            "900000",
            "64 KiB",
            "maximum `200`",
            "default `50`",
        ] {
            assert!(docs.contains(number), "docs/tools.md lacks limit {number}");
        }
        assert!(docs.contains("screen"), "screen support must be documented");
    }

    #[test]
    fn setup_guide_read_example_deserializes() {
        let guide = include_str!("../../docs/skills/setup.md");
        let mut examples = 0;
        let mut in_json = false;
        let mut block = String::new();
        for line in guide.lines() {
            if line.trim() == "```json" {
                in_json = true;
                block.clear();
                continue;
            }
            if !in_json {
                continue;
            }
            if line.trim() == "```" {
                in_json = false;
                if block.contains("\"connection_id\"") && block.contains("\"document\"") {
                    let request: ReadDocumentRequest =
                        serde_json::from_str(&block).unwrap_or_else(|error| {
                            panic!("read example does not deserialize: {error}\n{block}")
                        });
                    assert!(!request.connection_id.is_empty());
                    assert!(matches!(request.document, DocumentIdentifier::BufferId(_)));
                    assert_eq!(request.start, 0);
                    assert!(request.end > request.start);
                    examples += 1;
                }
                continue;
            }
            block.push_str(line);
            block.push('\n');
        }
        assert!(examples >= 1, "setup guide has no read example");
    }

    #[test]
    fn test_is_unix_socket_path() {
        // Unix socket paths should be detected
        assert!(is_unix_socket_path("/tmp/nvim.sock"));
        assert!(is_unix_socket_path("/tmp/nvim-mcp.test.sock"));
        assert!(is_unix_socket_path("/var/run/nvim.sock"));
        assert!(is_unix_socket_path("/usr/local/bin/nvim.sock"));

        // TCP addresses should not be detected as Unix sockets
        assert!(!is_unix_socket_path("127.0.0.1:6666"));
        assert!(!is_unix_socket_path("localhost:8080"));
        assert!(!is_unix_socket_path("192.168.1.1:9000"));
        assert!(!is_unix_socket_path("[::1]:6666"));
    }
}
