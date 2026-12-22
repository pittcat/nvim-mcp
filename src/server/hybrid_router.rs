use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dashmap::DashMap;
use rmcp::{
    ErrorData as McpError,
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext},
    model::{CallToolRequestParams, CallToolResult, Tool, ToolAnnotations},
    service::{RequestContext, RoleServer},
};
use tracing::{debug, instrument};

use crate::logging::request_context_id;

use super::core::NeovimMcpServer;

/// Prefix added to static tool descriptions that require `connection_id`.
pub(crate) const CONNECTION_ID_GUIDANCE: &str = "Requires connection_id: use the ID returned by connect after verifying the instance with list_instances, resolve_instance or inspect_instance, or reuse an active binding from connection_status or nvim-connections://.";

/// Guidance for a call that omitted the required `connection_id` field.
pub(crate) const MISSING_CONNECTION_ID_HINT: &str = "connection_id is missing. Obtain a verified connection_id from connect (after verifying the instance with list_instances, resolve_instance or inspect_instance) or from an active binding in connection_status or nvim-connections://, then pass it with this call.";

fn schema_requires_connection_id(schema: &serde_json::Map<String, serde_json::Value>) -> bool {
    schema
        .get("required")
        .and_then(|required| required.as_array())
        .is_some_and(|required| {
            required
                .iter()
                .any(|field| field.as_str() == Some("connection_id"))
        })
}

fn prepend_connection_guidance(tool: &mut Tool) {
    let description = tool.description.take();
    let text = match description {
        Some(description) if description.as_ref().starts_with(CONNECTION_ID_GUIDANCE) => {
            description.as_ref().to_string()
        }
        Some(description) if !description.trim().is_empty() => {
            format!("{CONNECTION_ID_GUIDANCE} {}", description.as_ref())
        }
        _ => CONNECTION_ID_GUIDANCE.to_string(),
    };
    tool.description = Some(text.into());
}

fn missing_connection_id_error(label: &str, tool_name: &str) -> McpError {
    McpError::invalid_params(
        format!(
            "{label} '{tool_name}' requires the connection_id parameter. {MISSING_CONNECTION_ID_HINT}"
        ),
        Some(serde_json::json!({
            "error_type": "missing_parameter",
            "parameter": "connection_id",
            "suggested_action": "obtain_verified_connection_id",
            "guidance": MISSING_CONNECTION_ID_HINT,
        })),
    )
}

/// Attach `structuredContent` parsed from the first JSON text content block so
/// old text-only clients and new structured clients see the same object. Other
/// content blocks (for example images in `read_image`) keep their order.
fn attach_structured_content(mut result: CallToolResult) -> CallToolResult {
    if let Some(first) = result.content.first()
        && let Some(text) = first.as_text()
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text.text)
        && value.is_object()
    {
        result.structured_content = Some(value);
    }
    result
}

/// Implementation of From<&dyn DynamicTool> for rmcp::model::Tool
///
/// This implementation automatically injects the `connection_id` parameter into the JSON schema
/// properties and required fields, ensuring that all dynamic tools are compatible with the
/// MCP protocol's requirement for connection-scoped operations.
///
/// The injected `connection_id` parameter follows the standard format:
/// - type: "string"
/// - description: "Unique identifier for the target Neovim instance"
/// - required: true (added to the required array if not already present)
impl From<&dyn DynamicTool> for Tool {
    fn from(val: &dyn DynamicTool) -> Self {
        let mut schema = val
            .input_schema()
            .as_object()
            .unwrap_or(&serde_json::Map::new())
            .clone();

        // Ensure there's a properties object
        let properties = schema
            .entry("properties".to_string())
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .expect("properties should be an object");

        // Add connection_id parameter if not already present
        properties
            .entry("connection_id".to_string())
            .or_insert_with(|| {
                serde_json::json!({
                    "type": "string",
                    "description": "Unique identifier for the target Neovim instance"
                })
            });

        // Add connection_id to required fields if not already present
        let required = schema
            .entry("required".to_string())
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .expect("required should be an array");

        if !required.iter().any(|v| v.as_str() == Some("connection_id")) {
            required.push(serde_json::json!("connection_id"));
        }
        let mut tool = Tool::new(val.name().to_owned(), val.description().to_owned(), schema);
        tool.annotations = Some(ToolAnnotations {
            title: Some(format!("Dynamic: {}", val.name())),
            read_only_hint: None,
            destructive_hint: None,
            idempotent_hint: None,
            open_world_hint: None,
        });
        tool
    }
}

/// Type alias for a single dynamic tool instance
pub type DynamicToolBox = Box<dyn DynamicTool>;

/// Implementation of Into<rmcp::model::Tool> for DynamicToolBox (Box<dyn DynamicTool>)
/// Delegates to the trait object implementation
impl From<&DynamicToolBox> for Tool {
    fn from(val: &DynamicToolBox) -> Self {
        val.as_ref().into()
    }
}

/// Type alias for connection-to-tool mapping for a specific tool name
pub type ConnectionToolMap = DashMap<String, DynamicToolBox>;

/// Type alias for the complete dynamic tools storage structure
pub type DynamicToolsStorage = Arc<DashMap<String, ConnectionToolMap>>;

/// Dynamic tool definition with async handler
#[allow(clippy::double_must_use)]
#[async_trait::async_trait]
pub trait DynamicTool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> &serde_json::Value;
    fn validate_input(&self, arguments: &serde_json::Value) -> Result<(), McpError>;

    async fn call(
        &self,
        client: crate::server::core::SharedNeovimClient,
        arguments: serde_json::Value,
    ) -> Result<CallToolResult, McpError>;
}

/// Hybrid router that combines static tools (from #[tool_router] macro) with dynamic tools
#[derive(Clone)]
pub struct HybridToolRouter {
    /// Static tools from #[tool_router] macro
    static_router: ToolRouter<NeovimMcpServer>,

    /// Static tools description overwrite (if any)
    static_tool_descriptions: HashMap<&'static str, &'static str>,

    /// Static tool names whose top-level schema requires `connection_id`,
    /// extracted once when the router is constructed.
    static_requires_connection_id: HashSet<String>,

    /// Dynamic tools by tool name, then by connection ID (tool_name -> connection_id -> tool)
    dynamic_tools: DynamicToolsStorage,

    /// Connection-specific tool mapping: connection_id -> tool_names
    connection_tools: Arc<DashMap<String, HashSet<String>>>,
}

impl HybridToolRouter {
    /// Create a new HybridToolRouter with the given static router
    pub fn new(
        static_router: ToolRouter<NeovimMcpServer>,
        static_tool_descriptions: HashMap<&'static str, &'static str>,
    ) -> Self {
        let static_requires_connection_id = static_router
            .list_all()
            .into_iter()
            .filter(|tool| schema_requires_connection_id(tool.input_schema.as_ref()))
            .map(|tool| tool.name.to_string())
            .collect();
        Self {
            static_router,
            static_tool_descriptions,
            static_requires_connection_id,
            dynamic_tools: Arc::new(DashMap::new()),
            connection_tools: Arc::new(DashMap::new()),
        }
    }

    /// Static tools with description overrides and connection guidance applied.
    pub fn list_static_tools(&self) -> Vec<Tool> {
        self.static_router
            .list_all()
            .into_iter()
            .map(|mut tool| {
                let name = tool.name.as_ref().to_owned();
                if let Some(desc) = self.static_tool_descriptions.get(name.as_str()) {
                    tool.description = Some(desc.to_owned().trim().into());
                }
                if self.static_requires_connection_id.contains(&name) {
                    prepend_connection_guidance(&mut tool);
                }
                tool
            })
            .collect()
    }

    /// Register a connection-specific tool with clean name (recommended approach)
    #[instrument(skip(self, tool))]
    pub fn register_dynamic_tool(
        &self,
        connection_id: &str,
        tool: DynamicToolBox,
    ) -> Result<(), McpError> {
        let tool_name = tool.name().to_owned();

        // Check if tool name conflicts with static tools
        if self.static_router.has_route(&tool_name) {
            return Err(McpError::invalid_params(
                format!("Tool name '{}' conflicts with static tool", tool_name),
                None,
            ));
        }

        debug!(
            "Registering connection tool '{}' for connection '{}'",
            tool_name, connection_id
        );

        // Get or create the tools map for this tool name
        let tools_for_name = self.dynamic_tools.entry(tool_name.clone()).or_default();

        // Store the tool for this connection
        tools_for_name.insert(connection_id.to_string(), tool);

        // Track which tools belong to this connection
        self.connection_tools
            .entry(connection_id.to_string())
            .or_default()
            .insert(tool_name);

        Ok(())
    }

    /// Remove all tools for a connection (called on disconnect)
    #[instrument(skip(self))]
    pub fn unregister_dynamic_tools(&self, connection_id: &str) {
        debug!("Unregistering all tools for connection '{}'", connection_id);

        if let Some((_, tool_names)) = self.connection_tools.remove(connection_id) {
            for tool_name in tool_names {
                if let Some(tools_for_name) = self.dynamic_tools.get(&tool_name) {
                    tools_for_name.remove(connection_id);
                    debug!(
                        "Removed dynamic tool '{}' for connection '{}'",
                        tool_name, connection_id
                    );

                    // Clean up empty tool name entries
                    if tools_for_name.is_empty() {
                        drop(tools_for_name); // Release the reference before removing
                        self.dynamic_tools.remove(&tool_name);
                    }
                }
            }
        }
    }

    /// Check if a tool exists (static or dynamic)
    pub fn has_tool(&self, tool_name: &str) -> bool {
        // Check dynamic tools first
        if let Some(tools_for_name) = self.dynamic_tools.get(tool_name)
            && !tools_for_name.is_empty()
        {
            return true;
        }

        // Check static tools
        self.static_router.has_route(tool_name)
    }

    /// List all available tools (static + dynamic) for MCP list_tools request
    #[instrument(skip(self))]
    pub fn list_all_tools(&self) -> Vec<Tool> {
        let mut tools = Vec::new();

        // 1. Get static tools from macro-generated router with description
        // overrides and connection guidance applied.
        tools.extend(self.list_static_tools());

        // 2. Add dynamic tools with proper metadata
        // For each tool name, we want to show one entry (representing all connections that have this tool)
        for tool_name_entry in self.dynamic_tools.iter() {
            let _tool_name = tool_name_entry.key();
            let connections_map = tool_name_entry.value();

            // Pick any tool from the connections to get metadata (they should all be the same)
            if let Some(first_tool_entry) = connections_map.iter().next() {
                let tool = first_tool_entry.value();
                let mut mcp_tool: Tool = tool.as_ref().into();

                // Update the title to show availability on multiple connections
                if let Some(ref mut annotations) = mcp_tool.annotations {
                    annotations.title = Some(format!(
                        "Dynamic: {} (available on {} connections)",
                        tool.name(),
                        connections_map.len()
                    ));
                }

                tools.push(mcp_tool);
            }
        }

        // Sort tools by name for consistent ordering
        tools.sort_by(|a, b| a.name.cmp(&b.name));

        debug!(
            "Listed {} total tools ({} static + {} unique dynamic)",
            tools.len(),
            self.static_router.list_all().len(),
            self.dynamic_tools.len()
        );

        tools
    }

    /// List tools for a specific connection (useful for debugging)
    #[instrument(skip(self))]
    pub fn list_connection_tools(&self, connection_id: &str) -> Vec<Tool> {
        let mut tools = Vec::new();

        // Add static tools (always available)
        tools.extend(self.list_static_tools());

        // Add connection-specific dynamic tools
        if let Some(tool_names) = self.connection_tools.get(connection_id) {
            for tool_name in tool_names.iter() {
                if let Some(tools_for_name) = self.dynamic_tools.get(tool_name)
                    && let Some(tool) = tools_for_name.get(connection_id)
                {
                    let mut mcp_tool: Tool = tool.as_ref().into();

                    // Update annotations for connection-specific context
                    if let Some(ref mut annotations) = mcp_tool.annotations {
                        annotations.title = Some(format!("Connection: {}", connection_id));
                    }

                    tools.push(mcp_tool);
                }
            }
        }

        tools
    }

    /// Main tool call dispatch method for ServerHandler integration
    #[instrument(skip(self, server, arguments, _context))]
    pub async fn call_tool(
        &self,
        server: &NeovimMcpServer,
        tool_name: &str,
        arguments: serde_json::Value,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = request_context_id(&_context, tool_name);
        debug!(context_id = %context_id, "Routing tool: {}", tool_name);

        // 1. Try dynamic tools first (higher priority)
        if self.dynamic_tools.contains_key(tool_name) {
            return self
                .dispatch_dynamic_tool(server, tool_name, arguments, &context_id)
                .await;
        }

        // 2. Fallback to static tools
        debug!(context_id = %context_id, "Falling back to static tool: {}", tool_name);

        if self.static_requires_connection_id.contains(tool_name)
            && arguments.get("connection_id").is_none()
        {
            return Err(missing_connection_id_error("Tool", tool_name));
        }

        // Create ToolCallContext and delegate to static router
        let request_param = CallToolRequestParams {
            name: tool_name.to_string().into(),
            arguments: Some(
                arguments
                    .as_object()
                    .unwrap_or(&serde_json::Map::new())
                    .clone(),
            ),
            meta: None,
            task: None,
        };
        let tool_context = ToolCallContext::new(server, request_param, _context);
        let result = self.static_router.call(tool_context).await;
        if matches!(
            tool_name,
            "debug_sandbox"
                | "debug_reproduce_issue"
                | "debug_ui"
                | "debug_session"
                | "debug_breakpoint"
                | "debug_stack"
                | "theme_inspect_cursor"
                | "theme_get_highlight"
                | "theme_get_palette"
                | "theme_inspect_region"
                | "theme_get_screen"
                | "theme_check_contrast"
        ) {
            return result.map(attach_structured_content);
        }
        result
    }

    /// Dispatch a dynamic tool call for the connection named in `arguments`.
    ///
    /// `connection_id` is server-side routing metadata: it selects the
    /// per-connection variant but is not part of the plugin tool schema, so it
    /// is stripped before validation and execution. The client and the
    /// generation are pinned together so the looked-up tool can never run on a
    /// replacement channel.
    async fn dispatch_dynamic_tool(
        &self,
        server: &NeovimMcpServer,
        tool_name: &str,
        arguments: serde_json::Value,
        context_id: &str,
    ) -> Result<CallToolResult, McpError> {
        let connection_id = arguments
            .get("connection_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| missing_connection_id_error("Dynamic tool", tool_name))?
            .to_string();

        let pinned = server.get_connection_pinned(&connection_id)?;
        let tools_for_name = self.dynamic_tools.get(tool_name).ok_or_else(|| {
            McpError::invalid_request(
                format!("Dynamic tool '{tool_name}' is no longer registered"),
                None,
            )
        })?;
        let dynamic_tool = tools_for_name.get(&connection_id).ok_or_else(|| {
            McpError::invalid_request(
                format!(
                    "Dynamic tool '{tool_name}' not available for connection '{connection_id}'"
                ),
                None,
            )
        })?;

        debug!(
            context_id = %context_id,
            "Executing dynamic tool: {} for connection: {}",
            tool_name, connection_id
        );

        let mut business_arguments = arguments;
        if let Some(object) = business_arguments.as_object_mut() {
            object.remove("connection_id");
        }

        dynamic_tool.validate_input(&business_arguments)?;

        verify_generation(server, &connection_id, pinned.generation)?;

        dynamic_tool.call(pinned.client, business_arguments).await
    }

    /// Get count of dynamic tools for a connection
    pub fn get_connection_tool_count(&self, connection_id: &str) -> usize {
        self.connection_tools
            .get(connection_id)
            .map(|tools| tools.len())
            .unwrap_or(0)
    }

    /// Get total number of unique dynamic tool names
    pub fn get_dynamic_tool_count(&self) -> usize {
        self.dynamic_tools.len()
    }

    /// Get reference to static router (for compatibility)
    pub fn static_router(&self) -> &ToolRouter<NeovimMcpServer> {
        &self.static_router
    }

    /// Get connection-specific tools metadata for resource listing
    pub fn get_connection_tools_info(&self, connection_id: &str) -> Vec<(String, String, bool)> {
        let mut tools_info = Vec::new();

        // Add static tools (always available)
        for tool in self.list_static_tools() {
            tools_info.push((
                tool.name.to_string(),
                tool.description.unwrap_or_default().to_string(),
                true,
            ));
        }

        // Add connection-specific dynamic tools
        if let Some(tool_names) = self.connection_tools.get(connection_id) {
            for tool_name in tool_names.iter() {
                if let Some(tools_for_name) = self.dynamic_tools.get(tool_name)
                    && let Some(tool) = tools_for_name.get(connection_id)
                {
                    tools_info.push((tool.name().to_owned(), tool.description().to_owned(), false));
                }
            }
        }

        tools_info
    }
}

/// Refuse to run a tool looked up under `pinned_generation` when the
/// connection has since been replaced.
fn verify_generation(
    server: &NeovimMcpServer,
    connection_id: &str,
    pinned_generation: u64,
) -> Result<(), McpError> {
    if server.connection_generation(connection_id) == Some(pinned_generation) {
        return Ok(());
    }
    Err(McpError::invalid_request(
        format!(
            "Connection '{connection_id}' was replaced while the tool call was being prepared; retry against the current instance"
        ),
        Some(serde_json::json!({
            "connection_id": connection_id,
            "error_type": "context_changed",
            "suggested_action": "reselect"
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Mock implementation of DynamicTool for testing
    struct MockDynamicTool {
        name: String,
        description: String,
        schema: serde_json::Value,
    }

    #[async_trait::async_trait]
    impl DynamicTool for MockDynamicTool {
        fn name(&self) -> &str {
            &self.name
        }

        fn description(&self) -> &str {
            &self.description
        }

        fn input_schema(&self) -> &serde_json::Value {
            &self.schema
        }

        fn validate_input(&self, _arguments: &serde_json::Value) -> Result<(), McpError> {
            Ok(())
        }

        async fn call(
            &self,
            _client: crate::server::core::SharedNeovimClient,
            _arguments: serde_json::Value,
        ) -> Result<CallToolResult, McpError> {
            Ok(CallToolResult::success(vec![]))
        }
    }

    #[test]
    fn test_debug_prefixed_dynamic_tool_conflicts_with_static_router() {
        let router = HybridToolRouter::new(
            crate::server::tools::build_tool_router(),
            std::collections::HashMap::new(),
        );
        let make = |name: &str| {
            Box::new(MockDynamicTool {
                name: name.to_string(),
                description: "extension".to_string(),
                schema: json!({ "type": "object", "properties": {} }),
            }) as DynamicToolBox
        };

        // An extension without the prefix stays callable next to the new tools.
        assert!(router.register_dynamic_tool("conn", make("trace")).is_ok());
        assert!(router.has_tool("trace"));
        assert!(router.has_tool("debug_trace"));

        // The full name of a built-in entry point is refused.
        let error = router
            .register_dynamic_tool("conn", make("debug_trace"))
            .unwrap_err();
        assert!(error.message.contains("conflicts with static tool"));
        assert!(router.has_tool("debug_trace"));
    }

    #[test]
    fn test_dynamic_tool_into_mcp_tool() {
        let mock_tool = MockDynamicTool {
            name: "test_tool".to_string(),
            description: "A test tool".to_string(),
            schema: json!({
                "type": "object",
                "properties": {
                    "message": {
                        "type": "string",
                        "description": "A test message"
                    }
                },
                "required": ["message"]
            }),
        };

        // Test the Into<Tool> implementation
        let mcp_tool: Tool = (&mock_tool as &dyn DynamicTool).into();

        // Verify basic properties
        assert_eq!(mcp_tool.name, "test_tool");
        assert_eq!(mcp_tool.description.unwrap(), "A test tool");

        // Verify the schema was properly modified
        let schema = mcp_tool.input_schema;
        let properties = schema.get("properties").unwrap().as_object().unwrap();

        // Check that connection_id was injected
        assert!(properties.contains_key("connection_id"));
        let connection_id_prop = properties.get("connection_id").unwrap();
        assert_eq!(connection_id_prop.get("type").unwrap(), "string");
        assert_eq!(
            connection_id_prop.get("description").unwrap(),
            "Unique identifier for the target Neovim instance"
        );

        // Check that original properties are preserved
        assert!(properties.contains_key("message"));
        let message_prop = properties.get("message").unwrap();
        assert_eq!(message_prop.get("type").unwrap(), "string");
        assert_eq!(message_prop.get("description").unwrap(), "A test message");

        // Check that connection_id was added to required fields
        let required = schema.get("required").unwrap().as_array().unwrap();
        assert!(required.contains(&json!("connection_id")));
        assert!(required.contains(&json!("message")));

        // Check annotations
        assert!(mcp_tool.annotations.is_some());
        let annotations = mcp_tool.annotations.unwrap();
        assert_eq!(annotations.title.unwrap(), "Dynamic: test_tool");
    }

    #[test]
    fn test_dynamic_tool_into_mcp_tool_preserves_existing_connection_id() {
        let mock_tool = MockDynamicTool {
            name: "existing_connection_id_tool".to_string(),
            description: "A tool that already has connection_id".to_string(),
            schema: json!({
                "type": "object",
                "properties": {
                    "connection_id": {
                        "type": "string",
                        "description": "Custom connection ID description"
                    },
                    "data": {
                        "type": "string"
                    }
                },
                "required": ["connection_id", "data"]
            }),
        };

        // Test the Into<Tool> implementation
        let mcp_tool: Tool = (&mock_tool as &dyn DynamicTool).into();

        // Verify the schema
        let schema = mcp_tool.input_schema;
        let properties = schema.get("properties").unwrap().as_object().unwrap();

        // Check that the existing connection_id property was preserved (not overwritten)
        assert!(properties.contains_key("connection_id"));
        let connection_id_prop = properties.get("connection_id").unwrap();
        assert_eq!(connection_id_prop.get("type").unwrap(), "string");
        assert_eq!(
            connection_id_prop.get("description").unwrap(),
            "Custom connection ID description" // Original description preserved
        );

        // Check that required array doesn't have duplicates
        let required = schema.get("required").unwrap().as_array().unwrap();
        let connection_id_count = required
            .iter()
            .filter(|v| v.as_str() == Some("connection_id"))
            .count();
        assert_eq!(
            connection_id_count, 1,
            "connection_id should appear only once in required array"
        );
    }

    #[test]
    fn test_dynamic_tool_box_into_mcp_tool() {
        let mock_tool: DynamicToolBox = Box::new(MockDynamicTool {
            name: "boxed_tool".to_string(),
            description: "A boxed test tool".to_string(),
            schema: json!({
                "type": "object",
                "properties": {
                    "value": {
                        "type": "integer"
                    }
                },
                "required": ["value"]
            }),
        });

        // Test the Into<Tool> implementation for DynamicToolBox
        let mcp_tool: Tool = (&mock_tool).into();

        // Verify basic properties
        assert_eq!(mcp_tool.name, "boxed_tool");
        assert_eq!(mcp_tool.description.unwrap(), "A boxed test tool");

        // Verify connection_id was injected
        let schema = mcp_tool.input_schema;
        let properties = schema.get("properties").unwrap().as_object().unwrap();
        assert!(properties.contains_key("connection_id"));
        assert!(properties.contains_key("value"));

        let required = schema.get("required").unwrap().as_array().unwrap();
        assert!(required.contains(&json!("connection_id")));
        assert!(required.contains(&json!("value")));
    }

    struct RouterStubClient;

    #[async_trait::async_trait]
    impl crate::neovim::NeovimClientTrait for RouterStubClient {
        fn target(&self) -> Option<String> {
            Some("stub".to_string())
        }

        fn is_alive(&self) -> bool {
            true
        }

        async fn disconnect(&self) -> Result<String, crate::neovim::NeovimError> {
            Ok("disconnected".to_string())
        }

        async fn get_buffers(
            &self,
        ) -> Result<Vec<crate::neovim::client::BufferInfo>, crate::neovim::NeovimError> {
            Ok(Vec::new())
        }

        async fn execute_lua(
            &self,
            _code: &str,
        ) -> Result<rmpv::Value, crate::neovim::NeovimError> {
            Ok(rmpv::Value::Nil)
        }

        async fn execute_lua_with_args(
            &self,
            _code: &str,
            _args: Vec<rmpv::Value>,
        ) -> Result<rmpv::Value, crate::neovim::NeovimError> {
            Ok(rmpv::Value::Nil)
        }

        async fn execute_lua_bounded(
            &self,
            _code: &str,
            _args: Vec<rmpv::Value>,
            _timeout: std::time::Duration,
        ) -> Result<rmpv::Value, crate::neovim::NeovimError> {
            Ok(rmpv::Value::Nil)
        }

        async fn wait_for_notification(
            &self,
            notification_name: &str,
            _timeout_ms: u64,
        ) -> Result<crate::neovim::client::Notification, crate::neovim::NeovimError> {
            Ok(crate::neovim::client::Notification {
                name: notification_name.to_string(),
                args: Vec::new(),
                timestamp: std::time::SystemTime::now(),
            })
        }

        async fn navigate(
            &self,
            _document: crate::neovim::DocumentIdentifier,
            _position: crate::neovim::Position,
        ) -> Result<crate::neovim::client::NavigateResult, crate::neovim::NeovimError> {
            Ok(crate::neovim::client::NavigateResult {
                path: "stub".to_string(),
                line: 0,
                column: 0,
                buffer_id: None,
                window_id: None,
                focus_preserved: None,
                reused_window: None,
                created_window: None,
                centered: None,
            })
        }

        async fn read_document(
            &self,
            _document: crate::neovim::DocumentIdentifier,
            _start: i64,
            _end: i64,
        ) -> Result<String, crate::neovim::NeovimError> {
            Ok(String::new())
        }
    }

    /// A tool with a strict schema that records the arguments it receives.
    struct StrictEchoTool {
        seen: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    }

    #[async_trait::async_trait]
    impl DynamicTool for StrictEchoTool {
        fn name(&self) -> &str {
            "strict_echo"
        }

        fn description(&self) -> &str {
            "Echo one label; rejects unknown fields"
        }

        fn input_schema(&self) -> &serde_json::Value {
            static SCHEMA: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
            SCHEMA.get_or_init(|| {
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": { "label": { "type": "string" } },
                    "required": ["label"]
                })
            })
        }

        fn validate_input(&self, arguments: &serde_json::Value) -> Result<(), McpError> {
            if jsonschema::is_valid(self.input_schema(), arguments) {
                Ok(())
            } else {
                Err(McpError::invalid_params(
                    "strict schema rejected arguments",
                    None,
                ))
            }
        }

        async fn call(
            &self,
            _client: crate::server::core::SharedNeovimClient,
            arguments: serde_json::Value,
        ) -> Result<CallToolResult, McpError> {
            self.seen.lock().unwrap().push(arguments);
            Ok(CallToolResult::success(vec![]))
        }
    }

    #[tokio::test]
    async fn test_dynamic_tool_strips_connection_id_for_strict_schema() {
        let server = NeovimMcpServer::new();
        server.install_client("conn", Arc::new(RouterStubClient));
        let router = HybridToolRouter::new(
            crate::server::tools::build_tool_router(),
            std::collections::HashMap::new(),
        );
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        router
            .register_dynamic_tool("conn", Box::new(StrictEchoTool { seen: seen.clone() }))
            .expect("register strict tool");

        router
            .dispatch_dynamic_tool(
                &server,
                "strict_echo",
                json!({ "connection_id": "conn", "label": "ok" }),
                "test",
            )
            .await
            .expect("strict schema accepts arguments without routing metadata");

        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[json!({ "label": "ok" })],
            "the plugin sees only business arguments"
        );
    }

    #[test]
    fn test_dynamic_tool_refuses_replaced_generation() {
        let server = NeovimMcpServer::new();
        let generation = server.install_client("conn", Arc::new(RouterStubClient));
        verify_generation(&server, "conn", generation).expect("same generation passes");

        server.install_client("conn", Arc::new(RouterStubClient));
        let error = verify_generation(&server, "conn", generation).unwrap_err();
        assert_eq!(
            error.data.as_ref().and_then(|data| data.get("error_type")),
            Some(&json!("context_changed"))
        );
    }
}
