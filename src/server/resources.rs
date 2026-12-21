use rmcp::{
    ErrorData as McpError, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use tracing::{debug, instrument, warn};

use std::sync::Arc;
use std::time::Duration;

use super::core::NeovimMcpServer;
use super::subscriptions::{
    ResourceKind, SandboxResourceKind, SandboxResourceUri, encode_segment, parse_sandbox_uri,
    read_resource as read_subscription_resource, sandbox_screen_uri,
};
use crate::logging::request_context_id;
use crate::neovim::ui::history::MAX_TEXT_BYTES;
use crate::neovim::ui::{Frame, HistoryError};
use crate::server::debug::session::SandboxHandle;

fn new_resource(uri: &str, name: &str, description: Option<&str>) -> Resource {
    Resource {
        raw: RawResource {
            uri: uri.to_string(),
            name: name.to_string(),
            description: description.map(|s| s.to_string()),
            mime_type: Some("application/json".to_string()),
            size: None,
            icons: None,
            title: None,
            meta: None,
        },
        annotations: None,
    }
}
// Manual ServerHandler implementation to override tool methods
fn sandbox_resource_not_found() -> McpError {
    McpError::resource_not_found(
        "resource_not_found",
        Some(json!({ "error_type": "resource_not_found" })),
    )
}

fn new_resource_template(
    uri_template: &str,
    name: &str,
    description: Option<&str>,
) -> ResourceTemplate {
    ResourceTemplate {
        raw: RawResourceTemplate {
            uri_template: uri_template.to_string(),
            name: name.to_string(),
            title: None,
            description: description.map(str::to_string),
            mime_type: Some("application/json".to_string()),
            icons: None,
        },
        annotations: None,
    }
}

impl NeovimMcpServer {
    async fn current_sandbox_screen(
        &self,
        handle: &Arc<SandboxHandle>,
    ) -> Result<Arc<Frame>, McpError> {
        if let Some(terminal) = handle.terminal.as_ref() {
            return terminal
                .sync_frame(&handle.ui, false, Duration::from_millis(2000))
                .await
                .map_err(|message| {
                    let error_type = if message.to_ascii_lowercase().contains("gone")
                        || message.to_ascii_lowercase().contains("closed")
                        || message.to_ascii_lowercase().contains("identity changed")
                    {
                        "source_lost"
                    } else {
                        "sandbox_screen_unavailable"
                    };
                    McpError::resource_not_found(
                        "sandbox_screen_unavailable",
                        Some(json!({ "error_type": error_type })),
                    )
                });
        }
        handle.ui.latest().map_err(|error| match error {
            HistoryError::Closed => sandbox_resource_not_found(),
            HistoryError::Evicted(_) => McpError::resource_not_found(
                "frame_evicted",
                Some(json!({ "error_type": "frame_evicted" })),
            ),
            other => McpError::resource_not_found(
                "sandbox_screen_unavailable",
                Some(json!({ "error_type": other.code() })),
            ),
        })
    }

    async fn read_sandbox_resource(
        &self,
        resource: SandboxResourceUri,
        uri: &str,
    ) -> Result<ReadResourceResult, McpError> {
        let Some(handle) = self.debug_session.managed_sandbox(&resource.experiment_id) else {
            return Err(sandbox_resource_not_found());
        };
        let resource_kind = match &resource.kind {
            SandboxResourceKind::Screen => "screen",
            SandboxResourceKind::Frame(_) => "frame",
        };
        let frame = match &resource.kind {
            SandboxResourceKind::Screen => self.current_sandbox_screen(&handle).await?,
            SandboxResourceKind::Frame(frame_id) => {
                handle.ui.get(frame_id).map_err(|error| match error {
                    HistoryError::Evicted(_) => McpError::resource_not_found(
                        "frame_evicted",
                        Some(json!({ "error_type": "frame_evicted" })),
                    ),
                    HistoryError::Closed
                    | HistoryError::CrossSession(_)
                    | HistoryError::CrossExperiment(_)
                    | HistoryError::UnknownFrame(_)
                    | HistoryError::FutureStep(_)
                    | HistoryError::StaleGeneration(_)
                    | HistoryError::DesyncRequired(_)
                    | HistoryError::NoFrame
                    | HistoryError::EmptyText
                    | HistoryError::FrameTooLarge { .. }
                    | HistoryError::OutOfOrder { .. }
                    | HistoryError::InvalidParams(_) => sandbox_resource_not_found(),
                })?
            }
        };
        let mut payload = frame.page_json(0, None, MAX_TEXT_BYTES, None);
        if let Some(map) = payload.as_object_mut() {
            let next_cursor = map
                .get("page")
                .and_then(|page| page.get("next_cursor"))
                .cloned()
                .unwrap_or(Value::Null);
            let truncated_line = map
                .get("page")
                .and_then(|page| page.get("truncated_line"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            map.insert("experiment_id".to_string(), json!(resource.experiment_id));
            map.insert("resource_kind".to_string(), json!(resource_kind));
            map.insert(
                "backend".to_string(),
                json!(handle.spec.ui_backend().as_str()),
            );
            map.insert(
                "truncated".to_string(),
                json!(!next_cursor.is_null() || truncated_line),
            );
            map.insert("next_cursor".to_string(), next_cursor);
        }
        let text = serde_json::to_string_pretty(&payload).map_err(|error| {
            McpError::internal_error(
                "Failed to serialize sandbox screen resource",
                Some(json!({ "error": error.to_string() })),
            )
        })?;
        Ok(ReadResourceResult {
            contents: vec![ResourceContents::text(text, uri.to_string())],
        })
    }
}

impl ServerHandler for NeovimMcpServer {
    #[instrument(skip(self))]
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            instructions: None,
            capabilities: ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_resources()
                .enable_resources_subscribe()
                .build(),
            ..Default::default()
        }
    }

    #[instrument(skip(self))]
    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let context_id = request_context_id(&context, "list_resources");
        debug!(context_id = %context_id, "Listing available resources");

        let mut resources = vec![
            new_resource(
                "nvim-connections://",
                "Active Neovim Connections",
                Some("List of active Neovim connections"),
            ),
            new_resource(
                "nvim-tools://",
                "Tool Registration Overview",
                Some("Overview of all tools and their connection mappings"),
            ),
            new_resource(
                "nvim-instances://",
                "Discovered Neovim Instances",
                Some("Verified instances in the current project, with aliases and warnings"),
            ),
        ];

        // Add connection-specific resources
        for connection_entry in self.nvim_clients.iter() {
            let connection_id = connection_entry.key().clone();

            // Add connection-specific tools resource
            resources.push(new_resource(
                &format!("nvim-tools://{connection_id}"),
                &format!("Tools for Connection ({connection_id})"),
                Some(&format!(
                    "List of tools available for connection {connection_id}"
                )),
            ));
            for kind in ResourceKind::ALL {
                resources.push(new_resource(
                    &kind.uri(&connection_id),
                    &format!("{} ({connection_id})", kind.as_str()),
                    Some(kind.description()),
                ));
            }
        }
        for (experiment_id, backend) in self.debug_session.managed_sandbox_ids() {
            resources.push(new_resource(
                &sandbox_screen_uri(&experiment_id),
                &format!("Sandbox screen ({experiment_id})"),
                Some(&format!(
                    "Current {} screen frame with bounded text and pagination",
                    backend.as_str()
                )),
            ));
        }

        Ok(ListResourcesResult {
            resources,
            next_cursor: None,
            meta: None,
        })
    }

    #[instrument(skip(self))]
    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let mut resource_templates = Vec::new();
        for (experiment_id, backend) in self.debug_session.managed_sandbox_ids() {
            let encoded = encode_segment(&experiment_id);
            resource_templates.push(new_resource_template(
                &format!("nvim://sandbox/{encoded}/screen"),
                &format!("Sandbox screen ({experiment_id})"),
                Some(&format!("Current {} screen resource", backend.as_str())),
            ));
            resource_templates.push(new_resource_template(
                &format!("nvim://sandbox/{encoded}/frames/{{frame_id}}"),
                &format!("Sandbox frame ({experiment_id})"),
                Some("Immutable historical frame by encoded frame_id"),
            ));
        }
        Ok(ListResourceTemplatesResult {
            resource_templates,
            next_cursor: None,
            meta: None,
        })
    }

    #[instrument(skip(self))]
    async fn read_resource(
        &self,
        ReadResourceRequestParams { uri, .. }: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResult, McpError> {
        let context_id = request_context_id(&context, "read_resource");
        debug!(context_id = %context_id, "Reading resource: {}", uri);
        self.ensure_startup_connections().await;
        self.refresh_auto_connections().await;

        if let Some((kind, connection_id)) = ResourceKind::parse_uri(&uri) {
            let client = self.get_connection_pinned(&connection_id)?.client;
            let value = read_subscription_resource(client.as_ref(), kind).await?;
            return Ok(ReadResourceResult {
                contents: vec![ResourceContents::text(
                    serde_json::to_string_pretty(&value).map_err(|e| {
                        McpError::internal_error(
                            "Failed to serialize resource snapshot",
                            Some(json!({"error": e.to_string()})),
                        )
                    })?,
                    uri,
                )],
            });
        }
        if let Ok(resource) = parse_sandbox_uri(&uri) {
            return self.read_sandbox_resource(resource, &uri).await;
        }

        match uri.as_str() {
            "nvim-connections://" => {
                // A read of the connections resource is also a liveness pass:
                // confirmed-dead connections are pruned, timed-out connections
                // are marked `unresponsive`, and live identities are refreshed.
                let statuses = self.refresh_connection_liveness().await;
                let connections: Vec<_> = statuses
                    .into_iter()
                    .map(|status| {
                        json!({
                            "id": status.connection_id,
                            "target": status.target.clone().unwrap_or_else(|| "Unknown".to_string()),
                            "generation": status.generation,
                            "state": status.state,
                            "identity": status.identity,
                        })
                    })
                    .collect();

                Ok(ReadResourceResult {
                    contents: vec![ResourceContents::text(
                        serde_json::to_string_pretty(&connections).map_err(|e| {
                            McpError::internal_error(
                                "Failed to serialize connections",
                                Some(json!({"error": e.to_string()})),
                            )
                        })?,
                        uri,
                    )],
                })
            }
            "nvim-instances://" => {
                let list = crate::neovim::selection::list_instances(false).await;
                Ok(ReadResourceResult {
                    contents: vec![ResourceContents::text(
                        serde_json::to_string_pretty(&list).map_err(|e| {
                            McpError::internal_error(
                                "Failed to serialize instances",
                                Some(json!({"error": e.to_string()})),
                            )
                        })?,
                        uri,
                    )],
                })
            }
            "nvim-tools://" => {
                // Overview of all tools and their connection mappings
                let static_tools: Vec<_> = self
                    .hybrid_router
                    .static_router()
                    .list_all()
                    .into_iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "type": "static",
                            "available_to": "all_connections"
                        })
                    })
                    .collect();

                let mut connection_tools = json!({});
                for connection_entry in self.nvim_clients.iter() {
                    let connection_id = connection_entry.key();
                    let tools_info = self.hybrid_router.get_connection_tools_info(connection_id);
                    let dynamic_tools: Vec<_> = tools_info
                        .into_iter()
                        .filter(|(_, _, is_static)| !is_static) // Only show dynamic tools
                        .map(|(name, description, _)| {
                            json!({
                                "name": name,
                                "description": description,
                                "type": "dynamic"
                            })
                        })
                        .collect();

                    connection_tools[connection_id] = json!(dynamic_tools);
                }

                let overview = json!({
                    "static_tools": static_tools,
                    "connection_specific_tools": connection_tools
                });

                Ok(ReadResourceResult {
                    contents: vec![ResourceContents::text(
                        serde_json::to_string_pretty(&overview).map_err(|e| {
                            McpError::internal_error(
                                "Failed to serialize tools overview",
                                Some(json!({"error": e.to_string()})),
                            )
                        })?,
                        uri,
                    )],
                })
            }
            uri if uri.starts_with("nvim-tools://") => {
                // Handle connection-specific tool resources like "nvim-tools://{connection_id}"
                let connection_id = uri.strip_prefix("nvim-tools://").unwrap();

                if connection_id.is_empty() {
                    return Err(McpError::invalid_params(
                        "Missing connection ID in tools URI",
                        None,
                    ));
                }

                // Verify connection exists
                let _client = self.get_connection(connection_id)?;

                // Get clean tools info for this connection
                let tools_info_data = self.hybrid_router.get_connection_tools_info(connection_id);
                let tools_info: Vec<_> = tools_info_data
                    .into_iter()
                    .map(|(name, description, is_static)| {
                        json!({
                            "name": name,
                            "description": description,
                            "type": if is_static { "static" } else { "dynamic" },
                            "connection_id": connection_id
                        })
                    })
                    .collect();

                let result = json!({
                    "connection_id": connection_id,
                    "tools": tools_info,
                    "total_count": tools_info.len(),
                    "dynamic_count": self.hybrid_router.get_connection_tool_count(connection_id)
                });

                Ok(ReadResourceResult {
                    contents: vec![ResourceContents::text(
                        serde_json::to_string_pretty(&result).map_err(|e| {
                            McpError::internal_error(
                                "Failed to serialize connection tools",
                                Some(json!({"error": e.to_string()})),
                            )
                        })?,
                        uri,
                    )],
                })
            }
            _ => Err(McpError::resource_not_found(
                "resource_not_found",
                Some(json!({"uri": uri})),
            )),
        }
    }

    #[instrument(skip(self))]
    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let context_id = request_context_id(&context, "subscribe");
        debug!(context_id = %context_id, "Subscribing to resource: {}", request.uri);
        self.ensure_startup_connections().await;
        self.refresh_auto_connections().await;
        if let Ok(resource) = parse_sandbox_uri(&request.uri) {
            return match resource.kind {
                SandboxResourceKind::Frame(_) => Err(McpError::invalid_params(
                    "fixed sandbox frame resources are not subscribable",
                    Some(json!({ "error_type": "frame_not_subscribable" })),
                )),
                SandboxResourceKind::Screen => {
                    let Some(handle) = self.debug_session.managed_sandbox(&resource.experiment_id)
                    else {
                        return Err(sandbox_resource_not_found());
                    };
                    self.subscriptions
                        .subscribe_sandbox_screen(
                            request.uri,
                            context,
                            Arc::clone(&handle.ui),
                            handle.terminal.clone(),
                            handle.spec.ui_backend(),
                        )
                        .await
                }
            };
        }
        let Some((kind, connection_id)) = ResourceKind::parse_uri(&request.uri) else {
            return Err(McpError::invalid_params(
                format!("unknown subscribable resource URI: {}", request.uri),
                Some(json!({ "error_type": "invalid_params" })),
            ));
        };
        let pinned = self.get_connection_pinned(&connection_id)?;
        self.subscriptions
            .subscribe(
                request,
                context,
                &connection_id,
                pinned.generation,
                pinned.client,
                kind,
            )
            .await
    }

    #[instrument(skip(self))]
    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let context_id = request_context_id(&context, "unsubscribe");
        debug!(context_id = %context_id, "Unsubscribing from resource: {}", request.uri);
        let connection = if let Some((_, connection_id)) = ResourceKind::parse_uri(&request.uri) {
            self.connection_snapshot(&connection_id)
                .map(|snapshot| (snapshot.generation, snapshot.client))
        } else {
            None
        };
        self.subscriptions.unsubscribe(request, connection).await
    }

    // Override list_tools to use HybridToolRouter
    #[instrument(skip(self))]
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let context_id = request_context_id(&context, "list_tools");
        debug!(context_id = %context_id, "Listing tools (static + dynamic)");
        self.ensure_startup_connections().await;

        // Get tools from HybridToolRouter instead of static router
        let mut tools = self.hybrid_router.list_all_tools();

        for tool in &mut tools {
            if let Some(extra) = self.get_tool_extra_description(&tool.name) {
                if let Some(desc) = &mut tool.description {
                    // Follow the markdown format, ensuring two new lines between paragraphs
                    let new_desc = format!("{}\n\n{}", desc, extra).trim().to_string();
                    *desc = new_desc.into();
                } else {
                    tool.description = Some(extra.into());
                }
            }
        }

        if !self.tool_groups.is_empty() {
            tools.retain(|tool| self.tool_group_allows(tool.name.as_ref()));
        }

        if self.nvim_clients.is_empty() {
            debug!(context_id = %context_id, "No connections, filtering connection-aware tools");
            tools.retain(|tool| {
                !tool
                    .input_schema
                    .get("properties")
                    .map(|x| {
                        if let serde_json::Value::Object(x) = x {
                            x.contains_key("connection_id")
                        } else {
                            false
                        }
                    })
                    .unwrap_or_default()
            });
        }

        debug!(context_id = %context_id, "Listed {} tools", tools.len());

        Ok(ListToolsResult {
            tools,
            next_cursor: None,
            meta: None,
        })
    }

    // Override call_tool to use HybridToolRouter
    #[instrument(skip(self))]
    async fn call_tool(
        &self,
        CallToolRequestParams {
            name, arguments, ..
        }: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let context_id = request_context_id(&context, name.as_ref());
        debug!(context_id = %context_id, "Calling tool: {}", name);
        self.ensure_startup_connections().await;
        self.refresh_auto_connections().await;

        // Convert arguments to serde_json::Value
        let args = arguments.unwrap_or_default();
        let args_value = serde_json::to_value(args).map_err(|e| {
            McpError::invalid_params(
                "Failed to serialize arguments",
                Some(json!({"error": e.to_string()})),
            )
        })?;

        if !self.tool_group_allows(name.as_ref()) {
            return Err(McpError::invalid_params(
                format!("Tool '{name}' is not available in the configured tool group"),
                Some(json!({ "error_type": "tool_group_denied", "tool": name.as_ref() })),
            ));
        }
        // Use HybridToolRouter for dispatch
        let result = self
            .hybrid_router
            .call_tool(self, &name, args_value, context)
            .await;
        match &result {
            Ok(call_result) => debug!(
                context_id = %context_id,
                "Tool {} completed, content items: {}",
                name,
                call_result.content.len()
            ),
            Err(error) => warn!(
                context_id = %context_id,
                "Tool {} failed: {}",
                name,
                error
            ),
        }
        result
    }
}
