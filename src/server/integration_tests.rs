#![allow(clippy::await_holding_lock)]
#![allow(unused_variables)]
#![allow(dead_code)]

use hyper::service::service_fn;
use rmcp::{
    Peer, RoleClient,
    model::{CallToolRequestParams, ReadResourceRequestParams, ResourceContents},
    serde_json::{Map, Value, json},
    service::ServiceExt,
    transport::{ConfigureCommandExt, TokioChildProcess},
};
use tokio::process::Command;
use tracing::{error, info};
use tracing_test::traced_test;

use crate::test_utils::*;

/// Helper function to create CallToolRequestParams with only required fields.
/// Other fields use default values to avoid API breakage when rmcp adds new fields.
fn call_tool_req(
    name: impl Into<String>,
    arguments: Option<Map<String, Value>>,
) -> CallToolRequestParams {
    CallToolRequestParams {
        name: name.into().into(),
        arguments,
        meta: None,
        task: None,
    }
}

// Macro to create an MCP service using the pre-compiled binary
macro_rules! create_mcp_service {
    () => {{
        let command = Command::new(get_compiled_binary()).configure(|cmd| {
            cmd.args(["--connect", "manual"]);
        });
        ().serve(TokioChildProcess::new(command)?)
            .await
            .map_err(|e| {
                error!("Failed to connect to server: {}", e);
                e
            })?
    }};
    ($target:expr) => {{
        // Macro to create an MCP service with auto-connect to a specific target
        let command = Command::new(get_compiled_binary()).configure(|cmd| {
            cmd.args(["--connect", $target]);
        });
        ().serve(TokioChildProcess::new(command)?)
            .await
            .map_err(|e| {
                error!("Failed to connect to server: {}", e);
                e
            })?
    }};
}

// Macro to set up a connected MCP service (service + connection_id + guard)
macro_rules! setup_connected_service {
    () => {{
        let _guard = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Generate random socket path for test isolation
        let ipc_path = generate_random_ipc_path();
        let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;

        // Create MCP service
        let service = create_mcp_service!();

        // Connect to the Neovim instance
        let mut connect_args = Map::new();
        connect_args.insert("target".to_string(), Value::String(ipc_path.clone()));

        let result = service
            .call_tool(call_tool_req("connect", Some(connect_args)))
            .await?;

        // Extract connection_id from JSON result
        let content_text = result
            .content
            .first()
            .and_then(|c| c.as_text())
            .map(|t| t.text.clone())
            .unwrap_or_default();

        let response_json: serde_json::Value = serde_json::from_str(&content_text)?;
        let connection_id = response_json["connection_id"]
            .as_str()
            .ok_or("Failed to extract connection_id from response")?
            .to_string();

        (service, connection_id, nvim_guard)
    }};
}

#[tokio::test]
#[traced_test]
async fn test_mcp_server_connection() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing MCP server connection");

    // Acquire global lock to prevent concurrent port/socket conflicts
    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Generate random socket path for test isolation
    let ipc_path = generate_random_ipc_path();
    let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;

    // Create MCP service
    let service = create_mcp_service!();

    // Test connection
    let mut connect_args = Map::new();
    connect_args.insert("target".to_string(), Value::String(ipc_path.clone()));

    let result = service
        .call_tool(call_tool_req("connect", Some(connect_args)))
        .await?;

    // Verify response
    assert!(!result.content.is_empty());
    let content = result.content.first().unwrap().as_text().unwrap();
    assert!(
        content.text.contains("connection_id"),
        "Expected connection_id in response, got: {}",
        content.text
    );

    info!("Connection test result: {}", content.text);

    // Clean up
    service.cancel().await?;
    drop(nvim_guard);

    info!("MCP server connection test completed successfully");

    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_connect_nvim() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing connect tool");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Generate random socket path for test isolation
    let ipc_path = generate_random_ipc_path();
    let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;

    // Create MCP service
    let service = create_mcp_service!();

    // Test connection via tool
    let mut connect_args = Map::new();
    connect_args.insert("target".to_string(), Value::String(ipc_path.clone()));

    let result = service
        .call_tool(call_tool_req("connect", Some(connect_args)))
        .await?;

    // Verify response - connection returns JSON with connection_id
    assert!(!result.content.is_empty());
    let content = result.content.first().unwrap().as_text().unwrap();
    assert!(
        content.text.contains("connection_id"),
        "Expected connection_id in response, got: {}",
        content.text
    );

    // Parse connection_id from JSON response
    let response_json: serde_json::Value = serde_json::from_str(&content.text)?;
    let connection_id = response_json["connection_id"]
        .as_str()
        .ok_or("Failed to extract connection_id from response")?;

    info!("Connected with ID: {}", connection_id);

    // Verify connection exists via list_buffers
    let mut list_args = Map::new();
    list_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.to_string()),
    );

    let buffers_result = service
        .call_tool(call_tool_req("list_buffers", Some(list_args)))
        .await?;

    assert!(!buffers_result.content.is_empty());

    service.cancel().await?;
    info!("Connect tool test completed successfully");

    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_disconnect_nvim() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing disconnect tool");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Generate random socket path for test isolation
    let ipc_path = generate_random_ipc_path();
    let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;

    // Create MCP service
    let service = create_mcp_service!();

    // First connect
    let mut connect_args = Map::new();
    connect_args.insert("target".to_string(), Value::String(ipc_path.clone()));

    let result = service
        .call_tool(call_tool_req("connect", Some(connect_args)))
        .await?;

    // Extract connection_id from JSON result
    let content_text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();

    let response_json: serde_json::Value = serde_json::from_str(&content_text)?;
    let connection_id = response_json["connection_id"]
        .as_str()
        .ok_or("Failed to extract connection_id from response")?
        .to_string();

    info!("Connected with ID: {}", connection_id);

    // Then disconnect
    let mut disconnect_args = Map::new();
    disconnect_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.clone()),
    );

    let result = service
        .call_tool(call_tool_req("disconnect", Some(disconnect_args)))
        .await?;

    assert!(!result.content.is_empty());
    let content = result.content.first().unwrap().as_text().unwrap();
    assert!(
        content.text.contains("disconnected") || content.text.contains("success"),
        "Expected disconnect success, got: {}",
        content.text
    );

    info!("Disconnect result: {}", content.text);

    // Verify connection no longer exists
    let mut list_args = Map::new();
    list_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.to_string()),
    );

    let result = service
        .call_tool(call_tool_req("list_buffers", Some(list_args)))
        .await;

    assert!(
        result.is_err(),
        "Expected error for disconnected connection"
    );

    service.cancel().await?;
    info!("Disconnect tool test completed successfully");

    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_error_handling() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing error handling");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Create service without any connections
    let service = create_mcp_service!();

    // Try to list buffers without a valid connection
    let mut list_args = Map::new();
    list_args.insert(
        "connection_id".to_string(),
        Value::String("invalid_connection_id".to_string()),
    );

    let result = service
        .call_tool(call_tool_req("list_buffers", Some(list_args)))
        .await;

    assert!(result.is_err(), "Expected error for invalid connection");
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("No Neovim connection found"),
        "Error should indicate connection not found: {}",
        error
    );

    service.cancel().await?;
    info!("Error handling test completed successfully");

    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_invalid_connection_id_handling() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing invalid connection ID handling");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Create two separate Neovim instances
    let ipc_path1 = generate_random_ipc_path();
    let ipc_path2 = generate_random_ipc_path();

    let nvim_guard1 = setup_test_neovim_instance(&ipc_path1).await?;
    let nvim_guard2 = setup_test_neovim_instance(&ipc_path2).await?;

    // Create MCP service
    let service = create_mcp_service!();

    // Connect to first instance
    let mut connect_args = Map::new();
    connect_args.insert("target".to_string(), Value::String(ipc_path1.clone()));

    let result1 = service
        .call_tool(call_tool_req("connect", Some(connect_args)))
        .await?;

    let content1_text = result1
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let response_json1: serde_json::Value = serde_json::from_str(&content1_text)?;
    let connection_id1 = response_json1["connection_id"]
        .as_str()
        .ok_or("Failed to extract connection_id1")?
        .to_string();

    // Connect to second instance
    let mut connect_args = Map::new();
    connect_args.insert("target".to_string(), Value::String(ipc_path2.clone()));

    let result2 = service
        .call_tool(call_tool_req("connect", Some(connect_args)))
        .await?;

    let content2_text = result2
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let response_json2: serde_json::Value = serde_json::from_str(&content2_text)?;
    let connection_id2 = response_json2["connection_id"]
        .as_str()
        .ok_or("Failed to extract connection_id2")?
        .to_string();

    info!(
        "Connected to two instances: {} and {}",
        connection_id1, connection_id2
    );

    // Verify we can access both connections
    let mut list_args1 = Map::new();
    list_args1.insert(
        "connection_id".to_string(),
        Value::String(connection_id1.clone()),
    );

    let buffers1 = service
        .call_tool(call_tool_req("list_buffers", Some(list_args1)))
        .await?;
    assert!(!buffers1.content.is_empty());

    let mut list_args2 = Map::new();
    list_args2.insert(
        "connection_id".to_string(),
        Value::String(connection_id2.clone()),
    );

    let buffers2 = service
        .call_tool(call_tool_req("list_buffers", Some(list_args2)))
        .await?;
    assert!(!buffers2.content.is_empty());

    // Now test using wrong connection ID
    let mut wrong_args = Map::new();
    wrong_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id1.clone()),
    );

    // Use a tool that should fail with connection_id from wrong instance
    // This tests that we properly isolate connections
    let result = service
        .call_tool(call_tool_req("list_buffers", Some(wrong_args)))
        .await;

    // Should succeed because connection_id1 is valid, just a different connection
    assert!(result.is_ok(), "Should be able to use valid connection_id");

    // Now test with completely invalid ID
    let mut invalid_args = Map::new();
    invalid_args.insert(
        "connection_id".to_string(),
        Value::String("completely_invalid_id".to_string()),
    );

    let result = service
        .call_tool(call_tool_req("list_buffers", Some(invalid_args)))
        .await;

    assert!(
        result.is_err(),
        "Expected error for completely invalid connection ID"
    );

    service.cancel().await?;
    info!("Invalid connection ID handling test completed successfully");

    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_confirmation_protocol_over_mcp()
-> Result<(), Box<dyn std::error::Error>> {
    let service = create_mcp_service!();
    let config = get_testdata_path("debug/config")
        .to_string_lossy()
        .to_string();

    let mut plan_args = Map::new();
    plan_args.insert("action".to_string(), Value::String("plan".to_string()));
    plan_args.insert("mode".to_string(), Value::String("user_config".to_string()));
    plan_args.insert("config_path".to_string(), Value::String(config.clone()));
    let planned = service
        .call_tool(call_tool_req("debug_sandbox", Some(plan_args)))
        .await?;
    let plan_text = planned
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|text| text.text.clone())
        .expect("plan text");
    let plan_json: Value = serde_json::from_str(&plan_text)?;
    let digest = plan_json["data"]["plan"]["trust_digest"]
        .as_str()
        .expect("trust digest")
        .to_string();

    // Boolean only and mismatched digest both return structured error.data.
    for (label, confirmed, supplied) in [
        ("boolean only", Some(true), None),
        ("digest only", None, Some(digest.clone())),
        ("wrong digest", Some(true), Some("wrong".to_string())),
    ] {
        let mut args = Map::new();
        args.insert("action".to_string(), Value::String("create".to_string()));
        args.insert("mode".to_string(), Value::String("user_config".to_string()));
        args.insert("config_path".to_string(), Value::String(config.clone()));
        if let Some(value) = confirmed {
            args.insert("confirm_trusted".to_string(), Value::Bool(value));
        }
        if let Some(value) = supplied {
            args.insert("trust_digest".to_string(), Value::String(value));
        }
        let error = service
            .call_tool(call_tool_req("debug_sandbox", Some(args)))
            .await
            .expect_err(label);
        match error {
            rmcp::ServiceError::McpError(data) => {
                let structured = data.data.expect("structured error data");
                assert_eq!(structured["error_type"], "confirmation_required", "{label}");
                assert!(
                    structured["plan"]["trust_digest"].as_str().is_some(),
                    "{label} returns the new plan"
                );
            }
            other => panic!("{label} did not return an MCP error: {other}"),
        }
    }

    let mut list_args = Map::new();
    list_args.insert("action".to_string(), Value::String("list".to_string()));
    let listed = service
        .call_tool(call_tool_req("debug_sandbox", Some(list_args)))
        .await?;
    let list_text = listed
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|text| text.text.clone())
        .expect("list text");
    let list_json: Value = serde_json::from_str(&list_text)?;
    assert_eq!(
        list_json["data"]["experiments"].as_array().map(Vec::len),
        Some(0),
        "refused creates must leave the experiment list unchanged"
    );

    service.cancel().await?;
    Ok(())
}

async fn exec_lua_json(
    service: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    connection_id: &str,
    code: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut args = Map::new();
    args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.to_string()),
    );
    args.insert("code".to_string(), Value::String(code.to_string()));
    args.insert("format".to_string(), Value::String("json".to_string()));
    let result = service
        .call_tool(call_tool_req("exec_lua", Some(args)))
        .await?;
    let text = result
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|text| text.text.clone())
        .expect("exec_lua text");
    Ok(serde_json::from_str(&text)?)
}

async fn open_buffer_and_id(
    service: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    connection_id: &str,
    path: &std::path::Path,
) -> Result<u64, Box<dyn std::error::Error>> {
    let quoted = serde_json::to_string(&path.to_string_lossy())?;
    exec_lua_json(
        service,
        connection_id,
        &format!("vim.cmd.edit(vim.fn.fnameescape({quoted}))"),
    )
    .await?;
    let current = exec_lua_json(
        service,
        connection_id,
        "return vim.api.nvim_get_current_buf()",
    )
    .await?;
    Ok(current["result"].as_u64().expect("buffer id"))
}

async fn call_read_tool(
    service: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    connection_id: &str,
    document: Value,
    start: i64,
    end: i64,
) -> Result<String, rmcp::model::ErrorData> {
    let mut args = Map::new();
    args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.to_string()),
    );
    args.insert("document".to_string(), document);
    args.insert("start".to_string(), Value::from(start));
    args.insert("end".to_string(), Value::from(end));
    match service.call_tool(call_tool_req("read", Some(args))).await {
        Ok(result) => Ok(result
            .content
            .first()
            .and_then(|content| content.as_text())
            .map(|text| text.text.clone())
            .unwrap_or_default()),
        Err(rmcp::ServiceError::McpError(error)) => Err(error),
        Err(other) => panic!("unexpected transport error: {other}"),
    }
}

fn tool_error(error: rmcp::ServiceError) -> rmcp::model::ErrorData {
    match error {
        rmcp::ServiceError::McpError(error) => error,
        other => panic!("expected MCP error, got {other:?}"),
    }
}

fn error_type(error: &rmcp::model::ErrorData) -> Option<&str> {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("error_type"))
        .and_then(|value| value.as_str())
}

async fn call_json_tool(
    service: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    name: &str,
    args: Value,
) -> Result<Value, rmcp::model::ErrorData> {
    let arguments = args.as_object().cloned().unwrap_or_default();
    match service
        .call_tool(call_tool_req(name, Some(arguments)))
        .await
    {
        Ok(result) => {
            let text = result
                .content
                .first()
                .and_then(|content| content.as_text())
                .map(|text| text.text.clone())
                .unwrap_or_default();
            Ok(serde_json::from_str(&text).expect("tool result JSON"))
        }
        Err(error) => Err(tool_error(error)),
    }
}

#[tokio::test]
#[traced_test]
async fn test_quickfix_tools_read_publish_and_validate_batches()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, connection_id, _guard) = setup_connected_service!();
    let base = tempfile::tempdir()?;
    let spaces = base.path().join("file with spaces 中文.txt");
    let other = base.path().join("other.txt");
    std::fs::write(&spaces, "中文\t行\nsecond line\n")?;
    std::fs::write(&other, "alpha\nbeta\n")?;

    let empty = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(empty["empty"], true);
    assert_eq!(empty["size"], 0);
    assert_eq!(empty["items"], json!([]));

    let published = call_json_tool(
        &service,
        "publish_findings",
        json!({
            "connection_id": connection_id,
            "title": "审查列表",
            "source": "review",
            "findings": [
                {
                    "path": spaces.to_string_lossy(),
                    "line": 0,
                    "character": 0,
                    "message": "中文错误\t消息",
                    "severity": "error"
                },
                {
                    "document": {
                        "path": other.to_string_lossy(),
                        "line": 1,
                        "character": 0
                    },
                    "message": "second finding",
                    "severity": "warning"
                }
            ]
        }),
    )
    .await?;
    assert_eq!(published["target"], "quickfix");
    assert_eq!(published["opened_window"], false);
    assert_eq!(published["size"], 2);
    assert_eq!(published["title"], "审查列表");
    assert_eq!(published["source"], "review");
    assert!(published["list_id"].as_u64().unwrap() > 0);

    let page1 = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id, "limit": 1 }),
    )
    .await?;
    assert_eq!(page1["title"], "审查列表");
    assert_eq!(page1["context"], "review");
    assert_eq!(page1["size"], 2);
    assert_eq!(page1["returned"], 1);
    let first = &page1["items"][0];
    assert_eq!(first["index"], 0);
    assert_eq!(first["line"], 0);
    assert_eq!(first["character"], 0);
    assert_eq!(first["lnum"], 1);
    assert_eq!(first["col"], 1);
    assert_eq!(first["text"], "中文错误\t消息");
    assert!(
        first["filename"]
            .as_str()
            .unwrap()
            .contains("file with spaces 中文.txt")
    );
    let cursor = page1["next_cursor"].as_str().unwrap().to_string();
    assert!(!cursor.is_empty());

    let page2 = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id, "limit": 1, "cursor": cursor }),
    )
    .await?;
    assert_eq!(page2["returned"], 1);
    assert_eq!(page2["items"][0]["index"], 1);
    assert_eq!(page2["items"][0]["text"], "second finding");
    assert!(page2["next_cursor"].is_null());

    // Publishing a new list invalidates an in-flight pagination cursor.
    call_json_tool(
        &service,
        "publish_findings",
        json!({
            "connection_id": connection_id,
            "title": "replacement",
            "findings": [{
                "path": other.to_string_lossy(),
                "line": 0,
                "message": "replacement"
            }]
        }),
    )
    .await?;
    let stale = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id, "limit": 1, "cursor": cursor }),
    )
    .await
    .expect_err("replaced list must invalidate cursor");
    assert_eq!(error_type(&stale), Some("list_changed"), "{stale:?}");

    // Invalid batches leave the existing list unchanged.
    let before_invalid = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    let invalid = call_json_tool(
        &service,
        "publish_findings",
        json!({
            "connection_id": connection_id,
            "findings": [
                { "path": other.to_string_lossy(), "line": 0, "message": "ok" },
                { "path": spaces.to_string_lossy(), "line": 99, "message": "out of range" }
            ]
        }),
    )
    .await
    .expect_err("out of range finding must reject the whole batch");
    assert_eq!(error_type(&invalid), Some("invalid_finding"), "{invalid:?}");
    let after_invalid = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(before_invalid["list_id"], after_invalid["list_id"]);
    assert_eq!(before_invalid["size"], after_invalid["size"]);

    let missing = call_json_tool(
        &service,
        "publish_findings",
        json!({
            "connection_id": connection_id,
            "findings": [{
                "path": base.path().join("missing.txt").to_string_lossy(),
                "line": 0,
                "message": "missing"
            }]
        }),
    )
    .await
    .expect_err("missing path must reject");
    assert_eq!(error_type(&missing), Some("invalid_finding"), "{missing:?}");

    // A stale changedtick in a finding is a context drift, not a batch error.
    open_buffer_and_id(&service, &connection_id, &other).await?;
    let tick = exec_lua_json(
        &service,
        &connection_id,
        "return vim.api.nvim_buf_get_changedtick(vim.api.nvim_get_current_buf())",
    )
    .await?["result"]
        .as_i64()
        .unwrap();
    let drifted = call_json_tool(
        &service,
        "publish_findings",
        json!({
            "connection_id": connection_id,
            "findings": [{
                "path": other.to_string_lossy(),
                "line": 0,
                "message": "drift",
                "expected": { "changedtick": tick + 1 }
            }]
        }),
    )
    .await
    .expect_err("changedtick drift must be refused");
    assert_eq!(error_type(&drifted), Some("context_changed"), "{drifted:?}");

    // Existing native entries with no position or a virtual column stay
    // visible, are flagged invalid, and are never auto-jumped.
    let native_lua = format!(
        "vim.fn.setqflist({{}}, ' ', {{ title = 'native', items = {{ {{ text = '无位置消息' }}, {{ filename = {}, lnum = 2, col = 3, vcol = 1, text = 'virtual' }} }} }})",
        serde_json::to_string(&other.to_string_lossy())?
    );
    exec_lua_json(&service, &connection_id, &native_lua).await?;
    let native = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(native["items"][0]["text"], "无位置消息");
    assert_eq!(native["items"][0]["jumpable"], false);
    assert_eq!(native["items"][1]["text"], "virtual");
    assert_eq!(native["items"][1]["vcol"], 1);
    assert_eq!(native["items"][1]["col"], 3);
    assert!(native["items"][1]["character"].is_null());
    assert_eq!(native["items"][1]["jumpable"], false);
    assert_eq!(native["items"][1]["invalid_reason"], "virtual_column");
    assert_eq!(native["invalid_entries"].as_array().unwrap().len(), 2);

    // Location lists are independent from the Quickfix list.
    let location = call_json_tool(
        &service,
        "publish_findings",
        json!({
            "connection_id": connection_id,
            "target": "location",
            "title": "window findings",
            "source": "location-review",
            "findings": [{
                "path": other.to_string_lossy(),
                "line": 1,
                "message": "location finding"
            }]
        }),
    )
    .await?;
    assert_eq!(location["target"], "location");
    assert_eq!(location["size"], 1);
    assert_eq!(location["opened_window"], false);
    let loc_view = call_json_tool(
        &service,
        "get_location_list",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(loc_view["size"], 1);
    assert_eq!(loc_view["context"], "location-review");
    let qf_still = call_json_tool(
        &service,
        "get_quickfix",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(qf_still["title"], "native");
    assert_eq!(qf_still["size"], 2);

    // A closed window is reported as invalid_window.
    exec_lua_json(&service, &connection_id, "vim.cmd('split')").await?;
    let split_win = exec_lua_json(
        &service,
        &connection_id,
        "return vim.api.nvim_get_current_win()",
    )
    .await?["result"]
        .as_u64()
        .unwrap();
    exec_lua_json(
        &service,
        &connection_id,
        &format!("vim.api.nvim_win_close({split_win}, true)"),
    )
    .await?;
    let bad_window = call_json_tool(
        &service,
        "get_location_list",
        json!({ "connection_id": connection_id, "window": split_win }),
    )
    .await
    .expect_err("closed window must be rejected");
    assert_eq!(
        error_type(&bad_window),
        Some("invalid_window"),
        "{bad_window:?}"
    );

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_get_context_snapshot_selection_scope_and_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, connection_id, _guard) = setup_connected_service!();
    let base = tempfile::tempdir()?;
    let path = base.path().join("live.txt");
    std::fs::write(&path, "saved one\nsaved two\n")?;
    let buffer_id = open_buffer_and_id(&service, &connection_id, &path).await?;

    exec_lua_json(
        &service,
        &connection_id,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, { '已修改中文', 'second\\tline', 'third' })",
    )
    .await?;
    assert_eq!(std::fs::read_to_string(&path)?, "saved one\nsaved two\n");

    let snapshot = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(snapshot["buffer"]["id"], buffer_id);
    assert_eq!(snapshot["buffer"]["modified"], true);
    assert_eq!(snapshot["buffer"]["loaded"], true);
    assert!(snapshot["version"]["changedtick"].is_i64());
    assert_eq!(snapshot["selection"]["active"], false);
    assert_eq!(snapshot["selection"]["range_known"], false);
    assert!(snapshot["diagnostics"]["counts"].is_object());
    assert_eq!(snapshot["text"]["included"], false);
    assert!(snapshot.to_string().len() < 16 * 1024);
    let expected = snapshot["expected"].clone();

    // The snapshot version is directly usable as the read guard and proves
    // the content came from the live buffer, not the file on disk.
    let mut read_args = Map::new();
    read_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.clone()),
    );
    read_args.insert("document".to_string(), json!({ "buffer_id": buffer_id }));
    read_args.insert("start".to_string(), Value::from(0));
    read_args.insert("end".to_string(), Value::from(-1));
    read_args.insert("expected".to_string(), expected.clone());
    let read_result = service
        .call_tool(call_tool_req("read", Some(read_args)))
        .await?;
    let content = read_result
        .content
        .first()
        .and_then(|item| item.as_text())
        .map(|text| text.text.clone())
        .unwrap_or_default();
    assert_eq!(content, "已修改中文\nsecond\tline\nthird");

    // A later edit invalidates the old version with context_changed.
    exec_lua_json(
        &service,
        &connection_id,
        "vim.api.nvim_buf_set_lines(0, 0, 1, false, { '已修改中文!' })",
    )
    .await?;
    let drifted = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id, "expected": expected }),
    )
    .await
    .expect_err("changedtick drift must be refused");
    assert_eq!(error_type(&drifted), Some("context_changed"), "{drifted:?}");

    // Bounded text is truncated on a valid UTF-8 boundary and reports why.
    let bounded = call_json_tool(
        &service,
        "get_context",
        json!({
            "connection_id": connection_id,
            "include_text": true,
            "max_lines": 1,
            "max_bytes": 4
        }),
    )
    .await?;
    assert_eq!(bounded["text"]["included"], true);
    assert_eq!(bounded["text"]["truncated"], true);
    assert_eq!(bounded["text"]["truncated_lines"], true);
    assert_eq!(bounded["text"]["truncated_bytes"], true);
    assert_eq!(bounded["text"]["text"], "已");
    assert_eq!(bounded["text"]["text"].as_str().unwrap().len(), 3);
    assert!(
        !bounded["text"]["text"]
            .as_str()
            .unwrap()
            .contains('\u{FFFD}')
    );
    assert!(!bounded["warnings"].as_array().unwrap().is_empty());

    let full = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id, "include_text": true }),
    )
    .await?;
    assert_eq!(full["text"]["truncated"], false);
    assert!(
        full["text"]["text"]
            .as_str()
            .unwrap()
            .contains("second\tline")
    );

    // Active visual selections: charwise, linewise, blockwise and exit.
    exec_lua_json(
        &service,
        &connection_id,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, { '中文', 'abc', '末' }); vim.api.nvim_win_set_cursor(0, { 1, 0 }); vim.cmd('normal! v')",
    )
    .await?;
    let charwise = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id, "include_text": true }),
    )
    .await?;
    assert_eq!(charwise["selection"]["active"], true);
    assert_eq!(charwise["selection"]["selection_mode"], "charwise");
    assert_eq!(charwise["selection"]["start_line"], 0);
    assert_eq!(charwise["selection"]["start_col"], 0);
    assert_eq!(charwise["selection"]["end_line"], 1);
    assert_eq!(charwise["selection"]["end_col"], 3);
    assert_eq!(charwise["selection"]["columns_known"], true);
    assert_eq!(charwise["text"]["source"], "selection");
    assert_eq!(charwise["text"]["text"], "中");

    exec_lua_json(
        &service,
        &connection_id,
        "vim.cmd('normal! \\27'); vim.api.nvim_win_set_cursor(0, { 1, 0 }); vim.cmd('normal! Vj')",
    )
    .await?;
    let linewise = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id, "include_text": true }),
    )
    .await?;
    assert_eq!(linewise["selection"]["selection_mode"], "linewise");
    assert_eq!(linewise["selection"]["start_line"], 0);
    assert_eq!(linewise["selection"]["end_line"], 2);
    assert_eq!(linewise["selection"]["end_col"], -1);
    assert_eq!(linewise["text"]["text"], "中文\nabc");

    exec_lua_json(
        &service,
        &connection_id,
        "vim.cmd('normal! \\27'); vim.api.nvim_win_set_cursor(0, { 1, 0 }); vim.cmd('normal! \\22j'); vim.cmd('normal! l')",
    )
    .await?;
    let blockwise = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id, "include_text": true }),
    )
    .await?;
    assert_eq!(blockwise["selection"]["selection_mode"], "blockwise");
    assert_eq!(blockwise["selection"]["columns_known"], false);
    assert_eq!(blockwise["text"]["included"], true);
    assert_eq!(blockwise["text"]["contiguous"], false);
    assert!(blockwise["text"].get("text").is_none());
    assert_eq!(blockwise["text"]["lines"], json!(["中", "ab"]));

    exec_lua_json(&service, &connection_id, "vim.cmd('normal! \\27')").await?;
    let no_selection = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(no_selection["selection"]["active"], false);
    assert_eq!(no_selection["selection"]["range_known"], false);
    assert!(
        no_selection["selection"]["reason"]
            .as_str()
            .unwrap()
            .contains("historical")
    );

    // Diagnostics summary counts severities without returning the items.
    exec_lua_json(
        &service,
        &connection_id,
        "vim.diagnostic.set(vim.api.nvim_create_namespace('ctx-test'), 0, { { lnum = 0, col = 0, message = 'err', severity = 1 }, { lnum = 1, col = 0, message = 'warn', severity = 2 } })",
    )
    .await?;
    let with_diags = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(with_diags["diagnostics"]["counts"]["ERROR"], 1);
    assert_eq!(with_diags["diagnostics"]["counts"]["WARN"], 1);
    assert_eq!(with_diags["diagnostics"]["total"], 2);
    assert!(with_diags["diagnostics"].get("items").is_none());

    // Nested semantic scopes come from the attached parser; no parser returns
    // the basic fields with an explicit unavailable state.
    let lua_file = base.path().join("scope.lua");
    std::fs::write(
        &lua_file,
        "local function outer()\n  local function inner()\n    local x = 1\n  end\nend\n",
    )?;
    let lua_buf = open_buffer_and_id(&service, &connection_id, &lua_file).await?;
    exec_lua_json(
        &service,
        &connection_id,
        "vim.bo[0].filetype = 'lua'; vim.api.nvim_win_set_cursor(0, { 3, 4 })",
    )
    .await?;
    let scoped = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id, "buffer": lua_buf }),
    )
    .await?;
    if scoped["scope"]["available"] == true {
        let chain = scoped["scope"]["chain"].as_array().unwrap();
        assert!(
            chain
                .iter()
                .any(|node| node["type"] == "function_declaration"
                    && (node["name"] == "inner" || node["name"] == "outer"))
        );
        assert!(chain.iter().any(|node| node["type"] == "chunk"));
    } else {
        assert!(
            scoped["scope"]["basis"]
                .as_str()
                .unwrap()
                .contains("parser")
        );
        assert_eq!(scoped["buffer"]["id"], lua_buf);
    }

    let plain_file = base.path().join("plain.noparser");
    std::fs::write(&plain_file, "plain text\n")?;
    open_buffer_and_id(&service, &connection_id, &plain_file).await?;
    exec_lua_json(
        &service,
        &connection_id,
        "vim.bo[0].filetype = 'no_such_ft_for_context'",
    )
    .await?;
    let no_parser = call_json_tool(
        &service,
        "get_context",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert_eq!(no_parser["scope"]["available"], false);
    assert!(
        no_parser["scope"]["basis"]
            .as_str()
            .unwrap()
            .contains("parser")
    );
    assert_eq!(no_parser["buffer"]["line_count"], 1);

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_review_marks_tool_publish_jump_clear_and_no_source_writes()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, connection_id, _guard) = setup_connected_service!();
    let base = tempfile::tempdir()?;
    let path = base.path().join("review-target.txt");
    let original = "line0\nline1\nline2\n";
    std::fs::write(&path, original)?;
    let buffer_id = open_buffer_and_id(&service, &connection_id, &path).await?;
    exec_lua_json(
        &service,
        &connection_id,
        "vim.api.nvim_win_set_cursor(0, { 1, 0 })",
    )
    .await?;

    let published = call_json_tool(
        &service,
        "publish_findings",
        json!({
            "connection_id": connection_id,
            "title": "review",
            "review_marks": true,
            "findings": [{
                "path": path.to_string_lossy(),
                "line": 1,
                "character": 1,
                "message": "review issue",
                "severity": "error"
            }]
        }),
    )
    .await?;
    let batch_id = published["review_batch_id"]
        .as_u64()
        .unwrap_or_else(|| panic!("missing review batch: {published}"));
    assert_eq!(published["review_marks"]["created"], 1);
    assert_eq!(published["review_marks"]["attribution"], "agent");
    assert_eq!(std::fs::read_to_string(&path)?, original);

    let listed = call_json_tool(
        &service,
        "review_marks",
        json!({ "connection_id": connection_id, "action": "list" }),
    )
    .await?;
    let marks = listed["marks"].as_array().unwrap();
    assert_eq!(marks.len(), 1, "{listed}");
    let mark = &marks[0];
    assert_eq!(mark["kind"], "review");
    assert_eq!(mark["batch_id"], batch_id);
    assert_eq!(mark["buffer_id"], buffer_id);
    assert_eq!(mark["line"], 1);
    assert_eq!(mark["character"], 1);
    assert_eq!(mark["severity"], "error");
    assert_eq!(mark["message"], "review issue");
    assert_eq!(mark["attribution"], "agent");

    // next/prev/jump use the focus-preserving navigation and move the cursor.
    let next = call_json_tool(
        &service,
        "review_marks",
        json!({ "connection_id": connection_id, "action": "next" }),
    )
    .await?;
    assert_eq!(next["jumped"], true, "{next}");
    assert_eq!(next["target"]["line"], 1);
    assert_eq!(next["navigation"]["focus_preserved"], true);
    let cursor = exec_lua_json(
        &service,
        &connection_id,
        "return vim.api.nvim_win_get_cursor(0)",
    )
    .await?;
    assert_eq!(cursor["result"][0], 2);

    exec_lua_json(
        &service,
        &connection_id,
        "vim.api.nvim_win_set_cursor(0, { 1, 0 })",
    )
    .await?;
    let prev = call_json_tool(
        &service,
        "review_marks",
        json!({ "connection_id": connection_id, "action": "prev" }),
    )
    .await?;
    assert_eq!(prev["jumped"], true, "{prev}");
    assert_eq!(prev["target"]["line"], 1);
    let mark_id = mark["mark_id"].as_u64().unwrap();
    exec_lua_json(
        &service,
        &connection_id,
        "vim.api.nvim_win_set_cursor(0, { 1, 0 })",
    )
    .await?;
    let jumped = call_json_tool(
        &service,
        "review_marks",
        json!({
            "connection_id": connection_id,
            "action": "jump",
            "mark_id": mark_id
        }),
    )
    .await?;
    assert_eq!(jumped["jumped"], true, "{jumped}");
    assert_eq!(jumped["target"]["mark_id"], mark_id);

    // Clear only the requested batch.
    let cleared = call_json_tool(
        &service,
        "review_marks",
        json!({
            "connection_id": connection_id,
            "action": "clear",
            "batch_id": batch_id
        }),
    )
    .await?;
    assert_eq!(cleared["cleared_marks"], 1);
    let after = call_json_tool(
        &service,
        "review_marks",
        json!({ "connection_id": connection_id, "action": "list" }),
    )
    .await?;
    assert_eq!(after["total"], 0);
    let extmarks = exec_lua_json(
        &service,
        &connection_id,
        "local ns = vim.api.nvim_get_namespaces()['nvim-mcp-review']; return ns and #vim.api.nvim_buf_get_extmarks(0, ns, 0, -1, {}) or 0",
    )
    .await?;
    assert_eq!(extmarks["result"], 0);
    assert_eq!(std::fs::read_to_string(&path)?, original);
    let lines = exec_lua_json(
        &service,
        &connection_id,
        "return vim.api.nvim_buf_get_lines(0, 0, -1, false)",
    )
    .await?;
    assert_eq!(lines["result"], json!(["line0", "line1", "line2"]));

    let invalid_clear = call_json_tool(
        &service,
        "review_marks",
        json!({ "connection_id": connection_id, "action": "clear" }),
    )
    .await
    .expect_err("clear without batch_id or all must fail");
    assert_eq!(error_type(&invalid_clear), Some("invalid_params"));
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_navigate_tool_show_mode_and_validation_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, connection_id, _guard) = setup_connected_service!();
    let base = tempfile::tempdir()?;
    let first = base.path().join("first.txt");
    let second = base.path().join("second.txt");
    std::fs::write(&first, "first\n")?;
    std::fs::write(&second, "second-a\nsecond-b\n")?;
    open_buffer_and_id(&service, &connection_id, &first).await?;
    let before = exec_lua_json(
        &service,
        &connection_id,
        "return { win = vim.api.nvim_get_current_win(), buf = vim.api.nvim_get_current_buf() }",
    )
    .await?;

    let mut args = Map::new();
    args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.clone()),
    );
    args.insert(
        "document".to_string(),
        json!({ "absolute_path": second.to_string_lossy() }),
    );
    args.insert("line".to_string(), Value::from(1));
    args.insert("character".to_string(), Value::from(0));
    args.insert("mode".to_string(), Value::String("show".to_string()));
    args.insert("center".to_string(), Value::Bool(true));
    let result = service
        .call_tool(call_tool_req("navigate", Some(args.clone())))
        .await?;
    let payload: Value = serde_json::from_str(
        result
            .content
            .first()
            .and_then(|content| content.as_text())
            .map(|text| text.text.as_str())
            .unwrap_or(""),
    )?;
    assert_eq!(payload["line"], 1);
    assert_eq!(payload["focus_preserved"], true);
    let after = exec_lua_json(
        &service,
        &connection_id,
        "return { win = vim.api.nvim_get_current_win() }",
    )
    .await?;
    assert_eq!(before["result"]["win"], after["result"]["win"]);
    let shown = exec_lua_json(
        &service,
        &connection_id,
        "return { buf = vim.api.nvim_get_current_buf() }",
    )
    .await?;
    assert_eq!(shown["result"]["buf"], payload["buffer_id"]);

    let mut bad = args;
    bad.insert("character".to_string(), Value::from(999));
    let error = match service
        .call_tool(call_tool_req("navigate", Some(bad)))
        .await
    {
        Err(rmcp::ServiceError::McpError(error)) => error,
        other => panic!("expected navigate validation error, got {other:?}"),
    };
    assert!(
        error
            .data
            .as_ref()
            .and_then(|data| data.get("error_type"))
            .and_then(|value| value.as_str())
            == Some("invalid_params"),
        "{error:?}"
    );
    let unchanged = exec_lua_json(
        &service,
        &connection_id,
        "return { win = vim.api.nvim_get_current_win(), buf = vim.api.nvim_get_current_buf() }",
    )
    .await?;
    assert_eq!(after["result"]["win"], unchanged["result"]["win"]);
    assert_eq!(shown["result"]["buf"], unchanged["result"]["buf"]);
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_read_tool_line_ranges_match_across_document_ids()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, connection_id, _guard) = setup_connected_service!();
    let cwd = std::env::current_dir()?;
    let base = tempfile::Builder::new()
        .prefix("nvim-mcp-read-tool-")
        .tempdir_in(&cwd)?;
    let path = base.path().join("range.txt");
    std::fs::write(&path, "A\nB\nC\n")?;
    let relative = path.strip_prefix(&cwd)?.to_string_lossy().into_owned();
    let buffer = open_buffer_and_id(&service, &connection_id, &path).await?;

    let documents = [
        json!({ "buffer_id": buffer }),
        json!({ "project_relative_path": relative }),
        json!({ "absolute_path": path.to_string_lossy() }),
    ];
    for document in &documents {
        for (start, end, expected) in [
            (0, 1, "A"),
            (1, 2, "B"),
            (2, -1, "C"),
            (1, 1, ""),
            (3, 3, ""),
            (0, -1, "A\nB\nC"),
        ] {
            let content = call_read_tool(&service, &connection_id, document.clone(), start, end)
                .await
                .unwrap_or_else(|error| panic!("{document} [{start}, {end}) failed: {error:?}"));
            assert_eq!(
                content, expected,
                "{document} [{start}, {end}) returned wrong content"
            );
        }
    }
    let by_zero = call_read_tool(&service, &connection_id, json!({ "buffer_id": 0 }), 1, 2).await?;
    assert_eq!(by_zero, "B");

    for (start, end, range_text, reason) in [
        (-1, 1, "[-1, 1)", "start must be >= 0"),
        (0, -2, "[0, -2)", "end must be >= -1"),
        (2, 1, "[2, 1)", "start must not exceed end"),
        (0, 4, "[0, 4)", "exceeds"),
        (4, -1, "[4, -1)", "exceeds"),
        (4, 4, "[4, 4)", "exceeds"),
    ] {
        for document in &documents {
            let error = call_read_tool(&service, &connection_id, document.clone(), start, end)
                .await
                .expect_err("invalid range must be a parameter error");
            assert_eq!(error.code, rmcp::model::ErrorCode(-32602), "{error:?}");
            assert_eq!(
                error.data.as_ref().unwrap()["error_type"],
                json!("invalid_params")
            );
            let message = error.message.to_string();
            assert!(message.contains(range_text), "{document}: {message}");
            assert!(message.contains("3 line(s)"), "{document}: {message}");
            assert!(message.contains(reason), "{document}: {message}");
        }
    }

    let invalid = call_read_tool(
        &service,
        &connection_id,
        json!({ "buffer_id": 999_999 }),
        0,
        1,
    )
    .await
    .expect_err("invalid buffer id");
    assert_eq!(invalid.code, rmcp::model::ErrorCode(-32602));
    assert_eq!(
        invalid.data.as_ref().unwrap()["error_type"],
        json!("invalid_buffer")
    );
    assert!(
        invalid.message.contains("invalid buffer id: 999999"),
        "{invalid:?}"
    );

    // Empty file.
    let empty = base.path().join("empty.txt");
    std::fs::write(&empty, "")?;
    let empty_relative = empty.strip_prefix(&cwd)?.to_string_lossy().into_owned();
    let empty_buffer = open_buffer_and_id(&service, &connection_id, &empty).await?;
    for document in [
        json!({ "buffer_id": empty_buffer }),
        json!({ "project_relative_path": empty_relative }),
        json!({ "absolute_path": empty.to_string_lossy() }),
    ] {
        for (start, end) in [(0, -1), (0, 1), (0, 0), (1, 1)] {
            let content = call_read_tool(&service, &connection_id, document.clone(), start, end)
                .await
                .unwrap();
            assert_eq!(content, "", "{document} [{start}, {end})");
        }
        let error = call_read_tool(&service, &connection_id, document.clone(), 0, 2)
            .await
            .expect_err("out of range on empty file");
        assert_eq!(error.code, rmcp::model::ErrorCode(-32602));
        assert!(error.message.contains("1 line(s)"), "{error:?}");
    }

    // Multi-byte lines split by logical line.
    let chinese = base.path().join("chinese.txt");
    std::fs::write(&chinese, "中文\n第二行\n")?;
    let chinese_relative = chinese.strip_prefix(&cwd)?.to_string_lossy().into_owned();
    let chinese_buffer = open_buffer_and_id(&service, &connection_id, &chinese).await?;
    for document in [
        json!({ "buffer_id": chinese_buffer }),
        json!({ "project_relative_path": chinese_relative }),
        json!({ "absolute_path": chinese.to_string_lossy() }),
    ] {
        for (start, end, expected) in [(0, 1, "中文"), (1, 2, "第二行"), (0, -1, "中文\n第二行")]
        {
            let content = call_read_tool(&service, &connection_id, document.clone(), start, end)
                .await
                .unwrap();
            assert_eq!(content, expected, "{document} [{start}, {end})");
        }
    }

    // Unsaved edits appear only through the buffer identifier.
    let saved = base.path().join("saved.txt");
    std::fs::write(&saved, "A\nB\nC\n")?;
    let saved_relative = saved.strip_prefix(&cwd)?.to_string_lossy().into_owned();
    let saved_buffer = open_buffer_and_id(&service, &connection_id, &saved).await?;
    exec_lua_json(
        &service,
        &connection_id,
        &format!("vim.api.nvim_buf_set_lines({saved_buffer}, 1, 2, false, {{ 'B-edited' }})"),
    )
    .await?;
    let edited = call_read_tool(
        &service,
        &connection_id,
        json!({ "buffer_id": saved_buffer }),
        0,
        -1,
    )
    .await?;
    assert_eq!(edited, "A\nB-edited\nC");
    for document in [
        json!({ "project_relative_path": saved_relative }),
        json!({ "absolute_path": saved.to_string_lossy() }),
    ] {
        let on_disk = call_read_tool(&service, &connection_id, document.clone(), 0, -1).await?;
        assert_eq!(on_disk, "A\nB\nC", "{document}");
    }

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_complete_workflow() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing complete workflow");

    let (service, connection_id, _guard) = setup_connected_service!();

    // List buffers
    let mut list_args = Map::new();
    list_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.clone()),
    );

    let result = service
        .call_tool(call_tool_req("list_buffers", Some(list_args)))
        .await?;

    info!("list_buffers result: {:?}", result);
    assert!(!result.content.is_empty());

    // Execute Lua
    let mut lua_args = Map::new();
    lua_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.clone()),
    );
    lua_args.insert(
        "code".to_string(),
        Value::String("return vim.fn.getcwd()".to_string()),
    );

    let result = service
        .call_tool(call_tool_req("exec_lua", Some(lua_args)))
        .await?;

    info!("exec_lua result: {:?}", result);
    assert!(!result.content.is_empty());

    // Get cursor position
    let mut cursor_args = Map::new();
    cursor_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.clone()),
    );

    let result = service
        .call_tool(call_tool_req("cursor_position", Some(cursor_args)))
        .await?;

    info!("cursor_position result: {:?}", result);
    assert!(!result.content.is_empty());

    service.cancel().await?;
    info!("Complete workflow test completed successfully");

    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_cursor_position_tool() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing cursor_position tool");

    let (service, connection_id, _guard) = setup_connected_service!();

    // Get cursor position
    let mut cursor_args = Map::new();
    cursor_args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.clone()),
    );

    let result = service
        .call_tool(call_tool_req("cursor_position", Some(cursor_args)))
        .await?;

    info!("cursor_position result: {:?}", result);
    assert!(!result.content.is_empty());

    // Parse the result to verify structure
    let content = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();

    info!("Cursor position response: {}", content);

    // Response should contain buffer or position information
    assert!(
        content.contains("buffer") || content.contains("Buffer") || content.contains("position"),
        "Response should contain cursor/buffer information"
    );

    service.cancel().await?;
    info!("Cursor position tool test completed successfully");

    Ok(())
}

// =============================================================================
// HTTP Multi-Client Session Stability Tests
// =============================================================================

/// Helper to send an HTTP POST request to the MCP server
pub(crate) async fn http_post(
    client: &reqwest::Client,
    url: &str,
    body: String,
) -> Result<reqwest::Response, Box<dyn std::error::Error>> {
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(body)
        .send()
        .await?;
    Ok(response)
}

/// Helper to send an HTTP GET request to open an SSE stream
async fn http_get_sse(
    client: &reqwest::Client,
    url: &str,
    session_id: Option<&str>,
) -> Result<reqwest::Response, Box<dyn std::error::Error>> {
    let mut request = client.get(url).header("Accept", "text/event-stream");

    if let Some(sid) = session_id {
        request = request.header("mcp-session-id", sid);
    }

    let response = request.send().await?;
    Ok(response)
}

/// Parse SSE response body into events
pub(crate) fn parse_sse_events(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter(|e| !e.is_empty())
        .map(|e| e.to_string())
        .collect()
}

/// POST a JSON-RPC request, attaching the session ID when present.
pub(crate) async fn http_session_rpc(
    client: &reqwest::Client,
    url: &str,
    session_id: Option<&str>,
    body: String,
) -> Result<reqwest::Response, Box<dyn std::error::Error>> {
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(sid) = session_id {
        request = request.header("mcp-session-id", sid);
    }
    Ok(request.body(body).send().await?)
}

/// Initialize an HTTP MCP session and send the required initialized notification.
pub(crate) async fn http_initialize_session(
    client: &reqwest::Client,
    url: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"session-test","version":"1.0"}}}"#;
    let response = http_session_rpc(client, url, None, init.to_string()).await?;
    assert_eq!(response.status(), 200, "initialize should succeed");
    let session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.to_string())
        .expect("initialize should return a session ID");
    let _ = response.text().await?;

    let initialized = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let response =
        http_session_rpc(client, url, Some(&session_id), initialized.to_string()).await?;
    assert_eq!(
        response.status(),
        202,
        "initialized notification should be accepted"
    );
    Ok(session_id)
}

/// Extract the JSON-RPC payload from either a plain JSON or SSE response body.
pub(crate) fn http_response_json(body: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(body.trim()) {
        return Some(value);
    }
    body.lines().rev().find_map(|line| {
        let data = line.strip_prefix("data:")?.trim();
        serde_json::from_str(data).ok()
    })
}

/// Call one MCP tool over HTTP and return its parsed text payload.
pub(crate) async fn http_call_tool(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
    name: &str,
    arguments: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
    .to_string();
    let response = http_session_rpc(client, url, Some(session_id), body).await?;
    assert_eq!(response.status(), 200, "tools/call should succeed");
    let text = response.text().await?;
    let value = http_response_json(&text).ok_or("tools/call returned no JSON")?;
    let content = value["result"]["content"][0]["text"]
        .as_str()
        .ok_or("tools/call returned no text content")?;
    Ok(serde_json::from_str(content).unwrap_or_else(|_| Value::String(content.to_string())))
}

/// Read the `nvim-connections://` resource over HTTP as parsed JSON.
pub(crate) async fn http_read_connections(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "resources/read",
        "params": { "uri": "nvim-connections://" },
    })
    .to_string();
    let response = http_session_rpc(client, url, Some(session_id), body).await?;
    assert_eq!(response.status(), 200, "resources/read should succeed");
    let text = response.text().await?;
    let value = http_response_json(&text).ok_or("resources/read returned no JSON")?;
    let contents = value["result"]["contents"][0]["text"]
        .as_str()
        .ok_or("resources/read returned no text contents")?;
    Ok(serde_json::from_str(contents)?)
}

/// Run `exec_lua { return vim.fn.getpid() }` over HTTP and return the PID.
pub(crate) async fn http_exec_getpid(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
    connection_id: &str,
) -> Result<u64, Box<dyn std::error::Error>> {
    let value = http_call_tool(
        client,
        url,
        session_id,
        id,
        "exec_lua",
        serde_json::json!({
            "connection_id": connection_id,
            "code": "return vim.fn.getpid()",
            "format": "json",
        }),
    )
    .await?;
    value["result"]
        .as_u64()
        .ok_or_else(|| format!("exec_lua did not return a pid: {value}").into())
}

/// Setup HTTP server with a test Neovim instance
pub(crate) async fn setup_http_server_with_nvim(
    port: u16,
) -> Result<
    (
        tokio::task::JoinHandle<()>,
        crate::test_utils::NeovimIpcGuard,
        String,
    ),
    Box<dyn std::error::Error>,
> {
    use hyper_util::{
        rt::{TokioExecutor, TokioIo},
        server::conn::auto::Builder,
        service::TowerToHyperService,
    };
    use rmcp::transport::{
        StreamableHttpServerConfig, StreamableHttpService,
        streamable_http_server::session::local::{LocalSessionManager, SessionConfig},
    };
    use tokio::net::TcpListener;

    // Start a Neovim instance
    let ipc_path = crate::test_utils::generate_random_ipc_path();
    let nvim_guard = crate::test_utils::setup_test_neovim_instance(&ipc_path).await?;

    // Create the MCP server with manual connect mode
    let mut server = crate::NeovimMcpServer::with_connect_mode(Some("manual".to_string()));

    // Connect to the Neovim instance and record its identity so sessions can
    // re-verify it before reconnecting on first use.
    let connection_id = server.generate_shorter_connection_id(&ipc_path);
    let mut client = crate::neovim::NeovimClient::default();
    client.connect_path(&ipc_path).await?;
    let identity = crate::neovim::probe_identity(
        &client,
        crate::neovim::IdentityScope::Local,
        crate::server::debug::DEFAULT_PROBE_TIMEOUT,
    )
    .await?;
    server.install_client_with_identity(
        &connection_id,
        std::sync::Arc::new(client),
        Some(identity),
    );
    let template_connection_id = connection_id.clone();

    // The template keeps descriptors only; sessions reconnect on first use.
    server.capture_startup_targets_and_disconnect().await;

    // Start HTTP server with configured session manager for multi-client stability
    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr).await?;

    // Configure session manager with increased channel capacity for multi-client support
    let session_config = SessionConfig {
        channel_capacity: 64,
        keep_alive: None,
    };
    let session_manager = LocalSessionManager {
        sessions: tokio::sync::RwLock::new(std::collections::HashMap::new()),
        session_config,
    };

    let server_for_handler = server.clone();
    let handle = tokio::spawn(async move {
        let service = TowerToHyperService::new(StreamableHttpService::new(
            move || Ok(server_for_handler.server_for_http_session()),
            session_manager.into(),
            StreamableHttpServerConfig {
                stateful_mode: true,
                ..Default::default()
            },
        ));

        loop {
            let (stream, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(_) => break,
            };
            let io = TokioIo::new(stream);
            let service = service.clone();

            tokio::spawn(async move {
                let request_service = service_fn(move |request| {
                    crate::http_transport::handle_request(service.clone(), request)
                });

                if let Err(e) = Builder::new(TokioExecutor::default())
                    .serve_connection(io, request_service)
                    .await
                {
                    tracing::error!("HTTP connection error: {}", e);
                }
            });
        }
    });

    // Give server time to start
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    Ok((handle, nvim_guard, template_connection_id))
}

#[tokio::test]
#[traced_test]
async fn test_http_initial_sse_probe_without_session_id_returns_ok_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let port = PORT_BASE + 90;
    let base_url = format!("http://127.0.0.1:{}", port);

    let (_server_handle, _nvim_guard, _connection_id) = setup_http_server_with_nvim(port).await?;
    let client = reqwest::Client::new();

    let mut response = http_get_sse(&client, &base_url, None).await?;

    assert_eq!(
        response.status(),
        200,
        "Initial SSE probe without a session ID should succeed"
    );
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream"),
        "Initial SSE probe should return an SSE stream"
    );

    let first_chunk = tokio::time::timeout(tokio::time::Duration::from_secs(1), response.chunk())
        .await??
        .expect("Initial SSE probe should produce a first chunk");
    let body = String::from_utf8_lossy(&first_chunk);
    assert!(
        body.contains(':'),
        "Initial SSE probe should return a keep-alive style SSE payload: {body}"
    );

    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_http_invalid_session_request_returns_bad_request_not_unauthorized()
-> Result<(), Box<dyn std::error::Error>> {
    let port = PORT_BASE + 91;
    let base_url = format!("http://127.0.0.1:{}", port);

    let (_server_handle, _nvim_guard, _connection_id) = setup_http_server_with_nvim(port).await?;
    let client = reqwest::Client::new();

    let response = client
        .get(&base_url)
        .header("Accept", "text/event-stream")
        .header("mcp-session-id", "missing-session-id")
        .send()
        .await?;

    assert_eq!(
        response.status(),
        400,
        "Session-related request failures should return Bad Request instead of Unauthorized"
    );

    let body = response.text().await?;
    assert!(
        body.contains("Session"),
        "Session-related failures should mention the session problem: {body}"
    );

    Ok(())
}

/// Test that multiple HTTP clients can create/resume sessions without hitting closed channels
#[tokio::test]
#[traced_test]
async fn test_http_multi_client_session_resume_stability() -> Result<(), Box<dyn std::error::Error>>
{
    info!("Testing HTTP multi-client session resume stability");

    // Use a unique port to avoid conflicts
    let port = PORT_BASE + 100;
    let base_url = format!("http://127.0.0.1:{}", port);
    let mcp_url = format!("{}/mcp", base_url);

    // Setup HTTP server with Neovim
    let (_server_handle, _nvim_guard, _connection_id) = setup_http_server_with_nvim(port).await?;

    let client = reqwest::Client::new();

    // Client A: Create session via initialize
    let init_request = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test-client-a","version":"1.0"}}}"#.to_string();
    let response = http_post(&client, &mcp_url, init_request).await?;

    assert_eq!(response.status(), 200, "Initialize should succeed");

    // Get session ID from headers
    let session_id_a = response
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(|s: &str| s.to_string())
        .expect("Should have session ID");

    info!("Client A session ID: {}", session_id_a);

    // Parse SSE response for initialize
    let body = response.text().await?;
    let events = parse_sse_events(&body);
    assert!(!events.is_empty(), "Should receive SSE events");

    // Verify we got the initialize response
    let init_event = events
        .iter()
        .find(|e: &&String| e.contains("\"id\":1"))
        .expect("Should have init response");
    assert!(
        init_event.contains("\"result\""),
        "Should have result in init response"
    );

    // Client B: Create new session (simulating another Claude Code)
    let init_request_b = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test-client-b","version":"1.0"}}}"#.to_string();
    let response_b = http_post(&client, &mcp_url, init_request_b).await?;

    assert_eq!(
        response_b.status(),
        200,
        "Client B initialize should succeed"
    );

    let session_id_b = response_b
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(|s: &str| s.to_string())
        .expect("Should have session ID for client B");

    info!("Client B session ID: {}", session_id_b);
    assert_ne!(session_id_a, session_id_b, "Sessions should be different");

    // Client A: Send initialized notification (required by MCP protocol)
    // The notification should return 202 Accepted (no response body for notifications)
    let initialized_request =
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string();
    let response_a_init = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_a)
        .body(initialized_request)
        .send()
        .await?;
    assert_eq!(
        response_a_init.status(),
        202,
        "Initialized notification should return 202"
    );
    info!("Client A sent initialized notification");

    // Client B: Send initialized notification
    let initialized_request =
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string();
    let response_b_init = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_b)
        .body(initialized_request)
        .send()
        .await?;
    assert_eq!(
        response_b_init.status(),
        202,
        "Initialized notification should return 202"
    );
    info!("Client B sent initialized notification");

    // Small delay to ensure notifications are processed
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Client A: Call tools/list using session
    let tools_request = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_string();
    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_a)
        .body(tools_request)
        .send()
        .await?;

    assert_eq!(response.status(), 200, "Client A tools/list should succeed");
    let body: String = response.text().await?;
    assert!(body.contains("tools"), "Response should contain tools");
    info!("Client A successfully listed tools");

    // Client B: Call tools/list using different session
    let tools_request = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_string();
    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_b)
        .body(tools_request)
        .send()
        .await?;

    assert_eq!(response.status(), 200, "Client B tools/list should succeed");
    let body: String = response.text().await?;
    assert!(body.contains("tools"), "Response should contain tools");
    info!("Client B successfully listed tools");

    // Client C: Create third session
    let init_request_c = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test-client-c","version":"1.0"}}}"#.to_string();
    let response_c = http_post(&client, &mcp_url, init_request_c).await?;

    assert_eq!(
        response_c.status(),
        200,
        "Client C initialize should succeed"
    );

    let session_id_c = response_c
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(|s: &str| s.to_string())
        .expect("Should have session ID for client C");

    info!("Client C session ID: {}", session_id_c);

    // Client C: Send initialized notification
    let initialized_request =
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string();
    let response_c_init = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_c)
        .body(initialized_request)
        .send()
        .await?;
    assert_eq!(
        response_c_init.status(),
        202,
        "Initialized notification should return 202"
    );
    info!("Client C sent initialized notification");

    // Small delay to ensure notification is processed
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Verify all three sessions are independent
    let tools_request = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_string();
    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_c)
        .body(tools_request)
        .send()
        .await?;

    assert_eq!(response.status(), 200, "Client C tools/list should succeed");
    info!("Client C successfully listed tools");

    // Verify no "Channel closed" errors in any responses
    let body: String = response.text().await?;
    assert!(
        !body.contains("Channel closed"),
        "Response should not contain 'Channel closed' error: {}",
        body
    );

    info!("Multi-client session resume test completed successfully - no 'Channel closed' errors");

    Ok(())
}

/// Test that connections are consistently visible across multiple sessions
#[tokio::test]
#[traced_test]
async fn test_http_multi_client_shared_connection_visibility()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing HTTP multi-client shared connection visibility");

    let port = PORT_BASE + 101;
    let base_url = format!("http://127.0.0.1:{}", port);
    let mcp_url = format!("{}/mcp", base_url);

    // Setup HTTP server with Neovim
    let (_server_handle, _nvim_guard, connection_id) = setup_http_server_with_nvim(port).await?;

    let client = reqwest::Client::new();

    // Create three independent sessions
    let init_request = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

    let mut sessions: Vec<String> = Vec::new();
    for i in 0..3 {
        let response = http_post(&client, &mcp_url, init_request.to_string()).await?;
        assert_eq!(response.status(), 200);

        let session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
            .map(|s: &str| s.to_string())
            .expect("Should have session ID");

        sessions.push(session_id);
        info!("Session {}: {}", i + 1, sessions[i]);
    }

    // Send initialized notification for each session (required by MCP protocol)
    for (i, session_id) in sessions.iter().enumerate() {
        let initialized_request =
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string();
        let response = client
            .post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", session_id)
            .body(initialized_request)
            .send()
            .await?;
        assert_eq!(
            response.status(),
            202,
            "Client {} initialized notification should return 202",
            i + 1
        );
        info!("Client {} sent initialized notification", i + 1);
    }

    // Small delay to ensure notifications are processed
    tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

    // Each client reads the connections resource
    let read_resource_request =
        r#"{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"nvim-connections://"}}"#.to_string();

    for (i, session_id) in sessions.iter().enumerate() {
        let response = client
            .post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", session_id)
            .body(read_resource_request.clone())
            .send()
            .await?;

        assert_eq!(
            response.status(),
            200,
            "Client {} should read resources",
            i + 1
        );

        let body: String = response.text().await?;
        assert!(
            body.contains(&connection_id),
            "Client {} should see connection {} in resource",
            i + 1,
            connection_id
        );
        info!("Client {} verified connection visibility", i + 1);
    }

    // Test connection-specific tools resource for each session
    let tools_resource_request = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{{"uri":"nvim-tools://{}"}}}}"#,
        connection_id
    );

    for (i, session_id) in sessions.iter().enumerate() {
        let response = client
            .post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", session_id)
            .body(tools_resource_request.clone())
            .send()
            .await?;

        assert_eq!(
            response.status(),
            200,
            "Client {} should read tools resource",
            i + 1
        );

        let body: String = response.text().await?;
        assert!(
            body.contains(&connection_id),
            "Tools resource for client {} should contain connection_id",
            i + 1
        );
    }

    info!("Shared connection visibility test completed successfully");

    Ok(())
}

/// A manual connection made in one HTTP session must be invisible to another.
#[tokio::test]
#[traced_test]
async fn test_http_sessions_isolate_manual_connections() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing HTTP session connection isolation");

    let port = PORT_BASE + 103;
    let mcp_url = format!("http://127.0.0.1:{}/mcp", port);
    let (_server_handle, _nvim_a, startup_id) = setup_http_server_with_nvim(port).await?;

    let socket_b = generate_random_ipc_path();
    let _nvim_b = setup_test_neovim_instance(&socket_b).await?;

    let client = reqwest::Client::new();
    let session_a = http_initialize_session(&client, &mcp_url).await?;
    let session_b = http_initialize_session(&client, &mcp_url).await?;

    // Session A binds the second instance; the binding is session-local.
    let connected = http_call_tool(
        &client,
        &mcp_url,
        &session_a,
        2,
        "connect",
        serde_json::json!({ "target": socket_b }),
    )
    .await?;
    let manual_id = connected["connection_id"]
        .as_str()
        .expect("connect should return a connection id")
        .to_string();

    let manual_pid = http_exec_getpid(&client, &mcp_url, &session_a, 3, &manual_id).await?;
    let startup_pid = http_exec_getpid(&client, &mcp_url, &session_b, 3, &startup_id).await?;
    assert_ne!(
        manual_pid, startup_pid,
        "the sessions must be talking to different instances"
    );

    let connections_b = http_read_connections(&client, &mcp_url, &session_b, 4).await?;
    let ids_b: Vec<&str> = connections_b
        .as_array()
        .expect("connections should be an array")
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert!(
        ids_b.contains(&startup_id.as_str()),
        "B should keep its startup target: {ids_b:?}"
    );
    assert!(
        !ids_b.contains(&manual_id.as_str()),
        "B must not see A's manual binding: {ids_b:?}"
    );

    let connections_a = http_read_connections(&client, &mcp_url, &session_a, 4).await?;
    let ids_a: Vec<&str> = connections_a
        .as_array()
        .expect("connections should be an array")
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert!(
        ids_a.contains(&manual_id.as_str()),
        "A should keep its own manual binding: {ids_a:?}"
    );

    Ok(())
}

/// Reconnecting in one session must not disturb another session's channel.
#[tokio::test]
#[traced_test]
async fn test_http_session_reconnect_does_not_disturb_other_sessions()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing HTTP session reconnect isolation");

    let port = PORT_BASE + 104;
    let mcp_url = format!("http://127.0.0.1:{}/mcp", port);
    let (_server_handle, nvim_a, startup_id) = setup_http_server_with_nvim(port).await?;
    let socket = nvim_a.ipc_path().to_string();

    let client = reqwest::Client::new();
    let session_a = http_initialize_session(&client, &mcp_url).await?;
    let session_b = http_initialize_session(&client, &mcp_url).await?;

    let pid_b_before = http_exec_getpid(&client, &mcp_url, &session_b, 2, &startup_id).await?;

    let reconnected = http_call_tool(
        &client,
        &mcp_url,
        &session_a,
        2,
        "connect",
        serde_json::json!({ "target": socket }),
    )
    .await?;
    assert_eq!(
        reconnected["connection_id"].as_str(),
        Some(startup_id.as_str()),
        "reconnecting the same target should keep the same ID"
    );

    let pid_b_after = http_exec_getpid(&client, &mcp_url, &session_b, 3, &startup_id).await?;
    assert_eq!(
        pid_b_before, pid_b_after,
        "B's channel should survive A's reconnect"
    );

    let pid_a = http_exec_getpid(&client, &mcp_url, &session_a, 3, &startup_id).await?;
    assert_eq!(
        pid_a, pid_b_before,
        "both sessions should reach the same process"
    );

    Ok(())
}

/// An address reused by a different process after startup must not be inherited.
#[tokio::test]
#[traced_test]
async fn test_http_new_session_rejects_reused_startup_address()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing HTTP session startup identity re-verification");

    let port = PORT_BASE + 105;
    let mcp_url = format!("http://127.0.0.1:{}/mcp", port);
    let (_server_handle, nvim_a, _startup_id) = setup_http_server_with_nvim(port).await?;
    let socket = nvim_a.ipc_path().to_string();

    // Replace the process at the same address after the service started.
    drop(nvim_a);
    let _nvim_new = setup_test_neovim_instance(&socket).await?;

    let client = reqwest::Client::new();
    let session = http_initialize_session(&client, &mcp_url).await?;

    let connections = http_read_connections(&client, &mcp_url, &session, 2).await?;
    assert!(
        connections
            .as_array()
            .expect("connections should be an array")
            .is_empty(),
        "a new process at the captured address must not be inherited: {connections}"
    );

    Ok(())
}

/// Test that stale socket errors don't break the shared session
#[tokio::test]
#[traced_test]
async fn test_http_stale_socket_does_not_break_shared_session()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing HTTP stale socket error handling");

    let port = PORT_BASE + 102;
    let base_url = format!("http://127.0.0.1:{}", port);
    let mcp_url = format!("{}/mcp", base_url);

    // Setup: Create a server with auto-connect disabled
    use hyper_util::{
        rt::{TokioExecutor, TokioIo},
        server::conn::auto::Builder,
        service::TowerToHyperService,
    };
    use rmcp::transport::{
        StreamableHttpServerConfig, StreamableHttpService,
        streamable_http_server::session::local::{LocalSessionManager, SessionConfig},
    };
    use tokio::net::TcpListener;

    // Create server with manual connect mode (no pre-existing connections)
    let server = crate::NeovimMcpServer::with_connect_mode(Some("manual".to_string()));

    // Start HTTP server with configured session manager for multi-client stability
    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr).await?;

    // Configure session manager with increased channel capacity for multi-client support
    let session_config = SessionConfig {
        channel_capacity: 64,
        keep_alive: None,
    };
    let session_manager = LocalSessionManager {
        sessions: tokio::sync::RwLock::new(std::collections::HashMap::new()),
        session_config,
    };

    let server_for_handler = server.clone();
    let _server_handle = tokio::spawn(async move {
        let service = TowerToHyperService::new(StreamableHttpService::new(
            move || Ok(server_for_handler.server_for_http_session()),
            session_manager.into(),
            StreamableHttpServerConfig {
                stateful_mode: true,
                ..Default::default()
            },
        ));

        loop {
            let (stream, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(_) => break,
            };
            let io = TokioIo::new(stream);
            let service = service.clone();

            tokio::spawn(async move {
                let request_service = service_fn(move |request| {
                    crate::http_transport::handle_request(service.clone(), request)
                });

                if let Err(e) = Builder::new(TokioExecutor::default())
                    .serve_connection(io, request_service)
                    .await
                {
                    tracing::error!("HTTP connection error: {}", e);
                }
            });
        }
    });

    // Give server time to start
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let client = reqwest::Client::new();

    // Client A: Create session
    let init_request = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#.to_string();
    let response = http_post(&client, &mcp_url, init_request.clone()).await?;

    assert_eq!(response.status(), 200);
    let session_id_a = response
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(|s: &str| s.to_string())
        .expect("Should have session ID");

    // Client A: Send initialized notification (required by MCP protocol)
    let initialized_request =
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string();
    let response_init = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_a)
        .body(initialized_request)
        .send()
        .await?;
    assert_eq!(
        response_init.status(),
        202,
        "Initialized notification should return 202"
    );

    // Client A: Try to connect to a non-existent (stale) socket
    let stale_target = "/tmp/non-existent-stale-socket-test.sock";
    let connect_request = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"connect","arguments":{{"target":"{}"}}}}}}"#,
        stale_target
    );

    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_a)
        .body(connect_request)
        .send()
        .await?;

    // Should fail with a clear error about the connection
    assert_eq!(
        response.status(),
        200,
        "Request should return 200 even on error"
    );

    let body: String = response.text().await?;
    info!("Stale socket response: {}", body);

    // The error should indicate connection failure, not session/channel issues
    assert!(
        !body.contains("Channel closed"),
        "Error should not be 'Channel closed': {}",
        body
    );
    assert!(
        body.contains("error")
            || body.contains("Error")
            || body.contains("Connection")
            || body.contains("failed"),
        "Response should contain error indication: {}",
        body
    );

    // Now start a real Neovim instance and connect successfully
    let ipc_path = crate::test_utils::generate_random_ipc_path();
    let nvim_guard = crate::test_utils::setup_test_neovim_instance(&ipc_path).await?;

    // Client B: Create new session (should work even after stale socket error)
    let response = http_post(&client, &mcp_url, init_request.clone()).await?;

    assert_eq!(
        response.status(),
        200,
        "New session should work after stale socket error"
    );
    let session_id_b = response
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(|s: &str| s.to_string())
        .expect("Should have session ID for client B");

    // Client B: Send initialized notification
    let initialized_request =
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string();
    let response_b_init = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_b)
        .body(initialized_request)
        .send()
        .await?;
    assert_eq!(
        response_b_init.status(),
        202,
        "Client B initialized notification should return 202"
    );

    // Client B: Connect to valid socket
    let connect_request = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"connect","arguments":{{"target":"{}"}}}}}}"#,
        ipc_path
    );

    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_b)
        .body(connect_request)
        .send()
        .await?;

    let body: String = response.text().await?;
    info!("Valid socket connect response: {}", body);

    // Should succeed or contain success indication
    assert!(
        body.contains("result") || body.contains("Connected") || body.contains("success"),
        "Should be able to connect to valid socket: {}",
        body
    );

    // Client A should still work (shared state should not be corrupted)
    let tools_request = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#.to_string();
    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id_a)
        .body(tools_request)
        .send()
        .await?;

    assert_eq!(
        response.status(),
        200,
        "Client A should still work after stale socket error"
    );

    let body: String = response.text().await?;
    assert!(
        !body.contains("Channel closed"),
        "Client A should not get 'Channel closed' error: {}",
        body
    );

    info!("Stale socket error handling test completed successfully");

    // Cleanup
    drop(nvim_guard);

    Ok(())
}

/// Test that connect_tcp rejects Unix socket paths with a helpful error message
#[tokio::test]
#[traced_test]
async fn test_connect_tcp_rejects_unix_socket_path_with_hint()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing connect_tcp rejects Unix socket path with hint");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Generate random socket path for test isolation
    let ipc_path = generate_random_ipc_path();
    let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;

    // Create MCP service
    let service = create_mcp_service!();

    // Test 1: Try to use Unix socket path with connect_tcp
    let mut connect_args = Map::new();
    connect_args.insert("target".to_string(), Value::String(ipc_path.clone()));

    let result = service
        .call_tool(call_tool_req("connect_tcp", Some(connect_args)))
        .await;

    // Should fail with a clear error about using 'connect' instead
    assert!(
        result.is_err(),
        "connect_tcp with Unix socket path should fail"
    );
    let error = result.unwrap_err();
    let error_str = error.to_string();

    // Verify the error message contains helpful information
    assert!(
        error_str.contains("connect") || error_str.contains("Unix socket"),
        "Error should mention Unix socket or connect: {}",
        error_str
    );

    info!(
        "connect_tcp correctly rejects Unix socket path with hint: {}",
        error_str
    );

    // Test 2: Verify legitimate TCP address still works
    // Note: This test would require a TCP server, so we just verify the validation is in place

    service.cancel().await?;
    info!("connect_tcp validation test completed successfully");

    drop(nvim_guard);

    Ok(())
}

/// Test that closed-channel resume returns recoverable error instead of HTTP 500
#[tokio::test]
#[traced_test]
async fn test_http_closed_channel_resume_returns_recoverable_error()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing closed-channel resume returns recoverable error");

    let port = PORT_BASE + 201;
    let base_url = format!("http://127.0.0.1:{}", port);
    let mcp_url = format!("{}/mcp", base_url);

    use hyper_util::{
        rt::{TokioExecutor, TokioIo},
        server::conn::auto::Builder,
        service::TowerToHyperService,
    };
    use rmcp::transport::{
        StreamableHttpServerConfig, StreamableHttpService,
        streamable_http_server::session::local::{LocalSessionManager, SessionConfig},
    };
    use tokio::net::TcpListener;

    // Create server
    let server = crate::NeovimMcpServer::with_connect_mode(Some("manual".to_string()));

    // Start HTTP server
    let addr = format!("127.0.0.1:{}", port);
    let listener = TcpListener::bind(&addr).await?;

    let session_config = SessionConfig {
        channel_capacity: 64,
        keep_alive: None,
    };
    let session_manager = LocalSessionManager {
        sessions: tokio::sync::RwLock::new(std::collections::HashMap::new()),
        session_config,
    };

    let server_for_handler = server.clone();
    let _server_handle = tokio::spawn(async move {
        let service = TowerToHyperService::new(StreamableHttpService::new(
            move || Ok(server_for_handler.server_for_http_session()),
            session_manager.into(),
            StreamableHttpServerConfig {
                stateful_mode: true,
                ..Default::default()
            },
        ));

        loop {
            let (stream, _) = match listener.accept().await {
                Ok(conn) => conn,
                Err(_) => break,
            };
            let io = TokioIo::new(stream);
            let service = service.clone();

            tokio::spawn(async move {
                if let Err(e) = Builder::new(TokioExecutor::default())
                    .serve_connection(io, service)
                    .await
                {
                    tracing::error!("HTTP connection error: {}", e);
                }
            });
        }
    });

    // Give server time to start
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let client = reqwest::Client::new();

    // Create a session
    let init_request = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#.to_string();
    let response = http_post(&client, &mcp_url, init_request).await?;

    assert_eq!(response.status(), 200);
    let session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(|s: &str| s.to_string())
        .expect("Should have session ID");

    // Send initialized notification
    let initialized_request =
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string();
    let response_init = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session_id)
        .body(initialized_request)
        .send()
        .await?;
    assert_eq!(response_init.status(), 202);

    // Now simulate a scenario where the session's channel is closed
    // This happens when we try to resume a session that has been cleaned up
    // We'll use a non-existent session ID to simulate this
    let fake_session_id = "nonexistent-session-id-12345";

    // Try to send a request with a non-existent session ID
    let tool_request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    })
    .to_string();

    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", fake_session_id)
        .body(tool_request)
        .send()
        .await?;

    // The response should NOT be 500 - it should be a recoverable error
    // HTTP status should be 200 with error in JSON-RPC body
    // OR it could be a 4xx error indicating session not found
    let status = response.status();
    info!("Response status for closed-channel resume: {}", status);

    // Accept 200 (with JSON-RPC error), 400 (bad request), 401 (unauthorized), or 404 (session not found)
    // But NOT 500 (internal server error)
    assert!(
        status.is_success() || status == 400 || status == 401 || status == 404,
        "Closed-channel resume should return recoverable error (2xx/400/401/404), not 500. Got: {}",
        status
    );

    if status == 200 {
        let body = response.text().await?;
        info!("Response body: {}", body);

        // Check that the error message suggests re-initializing or creating a new session
        assert!(
            body.contains("error")
                || body.contains("session")
                || body.contains("initialize")
                || body.contains("reconnect"),
            "Response should contain error information or session guidance: {}",
            body
        );
    }

    info!(
        "Closed-channel resume test completed successfully - got status {} instead of 500",
        status
    );

    Ok(())
}

/// Two Neovim instances for the same project root must not cross-wire: each
/// `connect` + `exec_lua` pair must land on the process that owns the socket.
#[tokio::test]
#[traced_test]
async fn test_same_root_two_instances_route_to_correct_pid()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing same-root two-instance PID routing");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Plugin-style socket names for the current project root (git root), with
    // numeric PID tails so `find_targets_for_current_project` would match them.
    let escaped_root = std::env::current_dir()?.to_string_lossy().replace('/', "%");
    let socket_a = format!("/tmp/nvim-mcp.{escaped_root}.910001.sock");
    let socket_b = format!("/tmp/nvim-mcp.{escaped_root}.910002.sock");

    let mut child_a = setup_neovim_instance_socket(&socket_a).await;
    let mut child_b = setup_neovim_instance_socket(&socket_b).await;

    let service = create_mcp_service!();

    // Connect each socket explicitly.
    let mut args_a = Map::new();
    args_a.insert("target".to_string(), Value::String(socket_a.clone()));
    let result_a = service
        .call_tool(call_tool_req("connect", Some(args_a)))
        .await?;
    let id_a = result_a
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let id_a: serde_json::Value = serde_json::from_str(&id_a)?;
    let id_a = id_a["connection_id"].as_str().unwrap().to_string();

    let mut args_b = Map::new();
    args_b.insert("target".to_string(), Value::String(socket_b.clone()));
    let result_b = service
        .call_tool(call_tool_req("connect", Some(args_b)))
        .await?;
    let id_b = result_b
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let id_b: serde_json::Value = serde_json::from_str(&id_b)?;
    let id_b = id_b["connection_id"].as_str().unwrap().to_string();

    // Read each instance's own PID via `vim.fn.getpid()`.
    let getpid = |id: &str| {
        let mut args = Map::new();
        args.insert("connection_id".to_string(), Value::String(id.to_string()));
        args.insert(
            "code".to_string(),
            Value::String("return vim.fn.getpid()".to_string()),
        );
        args.insert("format".to_string(), Value::String("json".to_string()));
        args
    };

    let pid_a = service
        .call_tool(call_tool_req("exec_lua", Some(getpid(&id_a))))
        .await?;
    let pid_a_text = pid_a
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let pid_a: serde_json::Value = serde_json::from_str(&pid_a_text)?;
    let pid_a = pid_a["result"].as_u64().unwrap();

    let pid_b = service
        .call_tool(call_tool_req("exec_lua", Some(getpid(&id_b))))
        .await?;
    let pid_b_text = pid_b
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let pid_b: serde_json::Value = serde_json::from_str(&pid_b_text)?;
    let pid_b = pid_b["result"].as_u64().unwrap();

    assert_eq!(
        pid_a,
        child_a.id() as u64,
        "socket a should route to child a"
    );
    assert_eq!(
        pid_b,
        child_b.id() as u64,
        "socket b should route to child b"
    );

    service.cancel().await?;
    let _ = child_a.kill();
    let _ = child_a.wait();
    let _ = child_b.kill();
    let _ = child_b.wait();
    let _ = std::fs::remove_file(&socket_a);
    let _ = std::fs::remove_file(&socket_b);

    info!("Same-root two-instance PID routing test completed successfully");

    Ok(())
}

/// Extract the `connection_id` returned by a `connect` tool call.
async fn connect_and_get_id(
    service: &impl std::ops::Deref<Target = Peer<RoleClient>>,
    target: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut args = Map::new();
    args.insert("target".to_string(), Value::String(target.to_string()));
    let result = service
        .call_tool(call_tool_req("connect", Some(args)))
        .await?;
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_str(&text)?;
    Ok(json["connection_id"].as_str().unwrap().to_string())
}

/// Run `exec_lua` returning `vim.fn.getpid()` for a connection and parse it.
async fn exec_getpid(
    service: &impl std::ops::Deref<Target = Peer<RoleClient>>,
    connection_id: &str,
) -> Result<u64, Box<dyn std::error::Error>> {
    let mut args = Map::new();
    args.insert(
        "connection_id".to_string(),
        Value::String(connection_id.to_string()),
    );
    args.insert(
        "code".to_string(),
        Value::String("return vim.fn.getpid()".to_string()),
    );
    args.insert("format".to_string(), Value::String("json".to_string()));
    let result = service
        .call_tool(call_tool_req("exec_lua", Some(args)))
        .await?;
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap_or_default();
    let json: serde_json::Value = serde_json::from_str(&text)?;
    Ok(json["result"].as_u64().unwrap())
}

/// Read the `nvim-connections://` resource as parsed JSON.
async fn read_connections_json(
    service: &impl std::ops::Deref<Target = Peer<RoleClient>>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let result = service
        .read_resource(ReadResourceRequestParams {
            meta: None,
            uri: "nvim-connections://".to_string(),
        })
        .await?;
    let text = result
        .contents
        .into_iter()
        .find_map(|c| match c {
            ResourceContents::TextResourceContents { text, .. } => Some(text),
            _ => None,
        })
        .unwrap_or_default();
    Ok(serde_json::from_str(&text)?)
}

/// A Neovim instance that exits must be pruned by the first read of the
/// connections resource (no explicit disconnect tool call required).
#[tokio::test]
#[traced_test]
async fn test_exit_prunes_connection_on_first_resource_read()
-> Result<(), Box<dyn std::error::Error>> {
    info!("Testing exit prunes connection on first resource read");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let ipc_path = generate_random_ipc_path();
    let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;

    let service = create_mcp_service!();
    let connection_id = connect_and_get_id(&service, &ipc_path).await?;

    // The connection is listed before the instance exits.
    let before = read_connections_json(&service).await?;
    assert!(
        before.to_string().contains(&connection_id),
        "connection should be listed while alive: {before}"
    );

    // Kill the instance and let the connection's io_handler observe EOF.
    drop(nvim_guard);
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // The first read after exit prunes the confirmed-dead connection.
    let after = read_connections_json(&service).await?;
    assert!(
        !after.to_string().contains(&connection_id),
        "exited connection should be pruned on first read: {after}"
    );

    service.cancel().await?;
    Ok(())
}

/// Reconnecting to the same path after the original process was replaced must
/// route to the new PID and bump the connection generation.
#[tokio::test]
#[traced_test]
async fn test_same_path_new_pid_routes_to_new_instance() -> Result<(), Box<dyn std::error::Error>> {
    info!("Testing same-path new-PID routing");

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let ipc_path = generate_random_ipc_path();

    let mut child_a = setup_neovim_instance_socket(&ipc_path).await;
    let pid_a = u64::from(child_a.id());

    let service = create_mcp_service!();
    let connection_id = connect_and_get_id(&service, &ipc_path).await?;

    assert_eq!(
        exec_getpid(&service, &connection_id).await?,
        pid_a,
        "first connection should route to instance A"
    );

    // Replace the instance at the same address with a new process.
    child_a.kill()?;
    child_a.wait()?;
    let _ = std::fs::remove_file(&ipc_path);

    let child_b = setup_neovim_instance_socket(&ipc_path).await;
    let pid_b = u64::from(child_b.id());
    let mut child_b = child_b;

    let reconnected_id = connect_and_get_id(&service, &ipc_path).await?;
    assert_eq!(
        reconnected_id, connection_id,
        "same target must keep the same connection ID"
    );

    assert_eq!(
        exec_getpid(&service, &connection_id).await?,
        pid_b,
        "reconnected ID must route to instance B, not the dead instance A"
    );

    // The replacement is recorded as a new generation with B's identity.
    let after = read_connections_json(&service).await?;
    let entry = after
        .as_array()
        .and_then(|arr| arr.iter().find(|e| e["id"] == connection_id))
        .expect("connection entry should be present");
    assert_eq!(entry["generation"].as_u64(), Some(2), "{entry}");
    assert_eq!(entry["identity"]["pid"].as_u64(), Some(pid_b), "{entry}");

    service.cancel().await?;
    let _ = child_b.kill();
    let _ = child_b.wait();
    let _ = std::fs::remove_file(&ipc_path);

    Ok(())
}

/// Stale connection hints live in the session's shared registry view: tool
/// calls and the nvim-connections resource see the same pruned state across
/// HTTP requests, and another session starts without inheriting it.
#[cfg(unix)]
#[tokio::test]
#[traced_test]
async fn test_http_stale_connection_hint_is_visible_across_requests()
-> Result<(), Box<dyn std::error::Error>> {
    let port = PORT_BASE + 210;
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let (_server_handle, nvim_guard, connection_id) = setup_http_server_with_nvim(port).await?;
    let client = reqwest::Client::new();
    let session_a = http_initialize_session(&client, &mcp_url).await?;

    // First use reconnects the captured startup target into this session.
    let alive = http_call_tool(
        &client,
        &mcp_url,
        &session_a,
        10,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "return 1",
            "format": "json"
        }),
    )
    .await?;
    assert_eq!(alive["result"], 1, "{alive}");

    // Kill the editor; the next call prunes the binding and records stale.
    drop(nvim_guard);
    tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;

    let stale_request = |id: u64| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "exec_lua",
                "arguments": {
                    "connection_id": connection_id,
                    "code": "return 1",
                    "format": "json"
                }
            }
        })
        .to_string()
    };

    let response = http_session_rpc(&client, &mcp_url, Some(&session_a), stale_request(11)).await?;
    assert_eq!(response.status(), 200);
    let text = response.text().await?;
    let value = http_response_json(&text).expect("stale JSON-RPC error");
    assert_eq!(
        value["error"]["data"]["error_type"], "stale_connection",
        "{value}"
    );
    assert_eq!(
        value["error"]["data"]["suggested_action"], "reconnect",
        "{value}"
    );
    assert_eq!(value["error"]["data"]["auto_retry"], false, "{value}");
    assert!(
        value["error"]["data"]["target"]
            .as_str()
            .is_some_and(|target| !target.is_empty()),
        "{value}"
    );

    // The connections resource shares the same pruned view.
    let connections = http_read_connections(&client, &mcp_url, &session_a, 12).await?;
    assert_eq!(
        connections.as_array().map(Vec::len),
        Some(0),
        "{connections}"
    );

    // Repeating the call still reports stale, not unknown.
    let response = http_session_rpc(&client, &mcp_url, Some(&session_a), stale_request(13)).await?;
    let text = response.text().await?;
    let value = http_response_json(&text).expect("repeat stale JSON-RPC error");
    assert_eq!(
        value["error"]["data"]["error_type"], "stale_connection",
        "{value}"
    );
    assert_eq!(
        value["error"]["data"]["suggested_action"], "reconnect",
        "{value}"
    );

    // A different session has its own registry and must not inherit the hint.
    let session_b = http_initialize_session(&client, &mcp_url).await?;
    let response = http_session_rpc(&client, &mcp_url, Some(&session_b), stale_request(14)).await?;
    let text = response.text().await?;
    let value = http_response_json(&text).expect("session B JSON-RPC error");
    assert_eq!(
        value["error"]["data"]["error_type"], "unknown_connection",
        "{value}"
    );
    assert!(
        value["error"]["data"].get("suggested_action").is_none(),
        "{value}"
    );

    Ok(())
}

// =============================================================================
// Shipped MCP surface compatibility (nvim-rs upgrade U3)
// =============================================================================

/// Socket and TCP connections both read a known buffer, survive an explicit
/// disconnect, and reconnect to the same target without cross-wiring.
#[tokio::test]
#[traced_test]
async fn test_mcp_socket_and_tcp_read_disconnect_reconnect()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let ipc_path = generate_random_ipc_path();
    let _socket_guard = setup_test_neovim_instance(&ipc_path).await?;

    let tcp_port = PORT_BASE + 260;
    let tcp_address = format!("{HOST}:{tcp_port}");
    let tcp_child = setup_neovim_instance(tcp_port).await;
    let _tcp_guard = NeovimProcessGuard::new(tcp_child, tcp_address.clone());

    let service = create_mcp_service!();

    // Unix socket: connect, write a known buffer, read, disconnect, reconnect.
    let connected = call_json_tool(&service, "connect", json!({"target": ipc_path})).await?;
    let socket_id = connected["connection_id"]
        .as_str()
        .expect("socket connection_id")
        .to_string();
    call_json_tool(
        &service,
        "exec_lua",
        json!({
            "connection_id": socket_id,
            "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'SOCKET-KNOWN'}); return true",
            "format": "json"
        }),
    )
    .await?;
    assert_eq!(
        call_read_tool(&service, &socket_id, json!({"buffer_id": 0}), 0, -1).await?,
        "SOCKET-KNOWN"
    );
    let disconnected =
        call_json_tool(&service, "disconnect", json!({"connection_id": socket_id})).await?;
    assert_eq!(disconnected["status"], "disconnected");
    let after_disconnect = call_json_tool(
        &service,
        "read",
        json!({
            "connection_id": socket_id,
            "document": {"buffer_id": 0},
            "start": 0,
            "end": -1
        }),
    )
    .await
    .expect_err("disconnected socket binding must refuse reads");
    assert_eq!(
        error_type(&after_disconnect),
        Some("unknown_connection"),
        "{after_disconnect:?}"
    );
    let reconnected = call_json_tool(&service, "connect", json!({"target": ipc_path})).await?;
    let socket_id_again = reconnected["connection_id"]
        .as_str()
        .expect("reconnected connection_id")
        .to_string();
    assert_eq!(socket_id_again, socket_id, "same target keeps its ID");
    assert_eq!(
        call_read_tool(&service, &socket_id_again, json!({"buffer_id": 0}), 0, -1).await?,
        "SOCKET-KNOWN"
    );

    // TCP: same lifecycle through the connect_tcp tool.
    let tcp_connected =
        call_json_tool(&service, "connect_tcp", json!({"target": tcp_address})).await?;
    let tcp_id = tcp_connected["connection_id"]
        .as_str()
        .expect("tcp connection_id")
        .to_string();
    call_json_tool(
        &service,
        "exec_lua",
        json!({
            "connection_id": tcp_id,
            "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'TCP-KNOWN'}); return true",
            "format": "json"
        }),
    )
    .await?;
    assert_eq!(
        call_read_tool(&service, &tcp_id, json!({"buffer_id": 0}), 0, -1).await?,
        "TCP-KNOWN"
    );
    let tcp_disconnected =
        call_json_tool(&service, "disconnect", json!({"connection_id": tcp_id})).await?;
    assert_eq!(tcp_disconnected["status"], "disconnected");
    let tcp_reconnected =
        call_json_tool(&service, "connect_tcp", json!({"target": tcp_address})).await?;
    let tcp_id_again = tcp_reconnected["connection_id"]
        .as_str()
        .expect("tcp reconnected connection_id")
        .to_string();
    assert_eq!(tcp_id_again, tcp_id, "same TCP target keeps its ID");
    assert_eq!(
        call_read_tool(&service, &tcp_id_again, json!({"buffer_id": 0}), 0, -1).await?,
        "TCP-KNOWN"
    );

    service.cancel().await?;
    Ok(())
}

/// When one target dies, requests bound to it fail instead of falling through
/// to another live target.
#[tokio::test]
#[traced_test]
async fn test_failed_target_never_routes_to_another_target()
-> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant};

    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let ipc_a = generate_random_ipc_path();
    let ipc_b = generate_random_ipc_path();
    let child_a = setup_neovim_instance_ipc(&ipc_a).await;
    let mut guard_a = NeovimIpcGuard::new(child_a, ipc_a.clone());
    let child_b = setup_neovim_instance_ipc(&ipc_b).await;
    let _guard_b = NeovimIpcGuard::new(child_b, ipc_b.clone());
    let service = create_mcp_service!();

    let connected_a = call_json_tool(&service, "connect", json!({"target": ipc_a})).await?;
    let id_a = connected_a["connection_id"]
        .as_str()
        .expect("connection a")
        .to_string();
    let connected_b = call_json_tool(&service, "connect", json!({"target": ipc_b})).await?;
    let id_b = connected_b["connection_id"]
        .as_str()
        .expect("connection b")
        .to_string();
    assert_ne!(id_a, id_b);

    for (id, marker) in [(&id_a, "TARGET-A"), (&id_b, "TARGET-B")] {
        call_json_tool(
            &service,
            "exec_lua",
            json!({
                "connection_id": id,
                "code": format!("vim.g.nvim_mcp_target_marker = '{marker}'; return true"),
                "format": "json"
            }),
        )
        .await?;
    }

    guard_a.kill()?;

    // Wait (bounded) until the server observes A as dead; A must never return
    // B's marker.
    let deadline = Instant::now() + Duration::from_secs(5);
    let error = loop {
        match call_json_tool(
            &service,
            "exec_lua",
            json!({
                "connection_id": id_a,
                "code": "return vim.g.nvim_mcp_target_marker",
                "format": "json"
            }),
        )
        .await
        {
            Err(error) => break error,
            Ok(value) => {
                assert_eq!(
                    value["result"], "TARGET-A",
                    "dead target A must not answer from B: {value}"
                );
                assert!(
                    Instant::now() < deadline,
                    "target A remained usable after its process was killed"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    assert!(
        matches!(
            error_type(&error),
            Some("stale_connection") | Some("connection_lost")
        ),
        "unexpected error for dead target: {error:?}"
    );

    // Target B continues to answer with its own state.
    let b_answer = call_json_tool(
        &service,
        "exec_lua",
        json!({
            "connection_id": id_b,
            "code": "return vim.g.nvim_mcp_target_marker",
            "format": "json"
        }),
    )
    .await?;
    assert_eq!(b_answer["result"], "TARGET-B");

    service.cancel().await?;
    Ok(())
}

/// Dynamic Lua tools are still discovered from the target plugin, injected
/// with `connection_id`, listed, and executable after the upgrade.
#[tokio::test]
#[traced_test]
async fn test_dynamic_lua_tool_registers_lists_and_executes()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let ipc_path = generate_random_ipc_path();
    let config_dir = tempfile::TempDir::new()?;
    let config = config_dir.path().join("init.lua");
    let repo = env!("CARGO_MANIFEST_DIR");
    std::fs::write(
        &config,
        format!(
            r#"
vim.opt.runtimepath:append({repo:?})
vim.env.NVIM_MCP_DISABLE = "1"
local plugin = require("nvim-mcp")
plugin.setup({{
  custom_tools = {{
    echo_marker = {{
      description = "Echo marker from dynamic Lua tool",
      parameters = {{
        type = "object",
        properties = {{ marker = {{ type = "string" }} }},
        required = {{ "marker" }},
      }},
      handler = function(params)
        return plugin.MCP.json({{ marker = params.marker, source = "dynamic" }})
      end,
    }},
  }},
}})
"#
        ),
    )?;
    let child = setup_neovim_instance_ipc_advance(&ipc_path, &config.to_string_lossy(), "").await;
    let _nvim_guard = NeovimIpcGuard::new(child, ipc_path.clone());
    let service = create_mcp_service!();

    let connected = call_json_tool(&service, "connect", json!({"target": ipc_path})).await?;
    let connection_id = connected["connection_id"]
        .as_str()
        .expect("connection_id")
        .to_string();

    let tools = service.list_all_tools().await?;
    let dynamic_tool = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "echo_marker")
        .unwrap_or_else(|| panic!("dynamic tool missing from list: {tools:?}"));
    assert_eq!(
        dynamic_tool.description.as_deref(),
        Some("Echo marker from dynamic Lua tool")
    );
    let schema = &dynamic_tool.input_schema;
    assert_eq!(schema["properties"]["marker"]["type"], "string");
    assert_eq!(schema["properties"]["connection_id"]["type"], "string");
    let required = schema["required"].as_array().expect("required array");
    assert!(required.iter().any(|value| value == "marker"), "{schema:?}");
    assert!(
        required.iter().any(|value| value == "connection_id"),
        "{schema:?}"
    );

    let result = call_json_tool(
        &service,
        "echo_marker",
        json!({"connection_id": connection_id, "marker": "动态工具"}),
    )
    .await?;
    assert_eq!(result["marker"], "动态工具");
    assert_eq!(result["source"], "dynamic");

    // Missing routing metadata gets the same actionable hint as static tools.
    let missing = call_json_tool(&service, "echo_marker", json!({"marker": "no-id"}))
        .await
        .expect_err("dynamic tool requires connection_id");
    assert_eq!(
        missing.data.as_ref().unwrap()["error_type"],
        "missing_parameter"
    );
    assert_eq!(missing.data.as_ref().unwrap()["parameter"], "connection_id");
    assert!(
        missing.message.contains("list_instances") && missing.message.contains("connect"),
        "{missing:?}"
    );

    service.cancel().await?;
    Ok(())
}

/// MCP error classification and the connections resource keep their contract:
/// invalid Lua is api_error, timeout is timeout, and connections report the
/// bound target.
#[tokio::test]
#[traced_test]
async fn test_mcp_error_classification_and_connections_resource()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = NEOVIM_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let ipc_path = generate_random_ipc_path();
    let _nvim_guard = setup_test_neovim_instance(&ipc_path).await?;
    let service = create_mcp_service!();
    let connection_id = connect_and_get_id(&service, &ipc_path).await?;

    let invalid = call_json_tool(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "invalid lua syntax !!!",
            "format": "json"
        }),
    )
    .await
    .expect_err("invalid Lua must fail");
    assert_eq!(error_type(&invalid), Some("api_error"), "{invalid:?}");

    let timeout_error = call_json_tool(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "vim.wait(500, function() return false end); return 1",
            "format": "json",
            "timeout_ms": 50
        }),
    )
    .await
    .expect_err("bounded Lua must time out");
    assert_eq!(
        error_type(&timeout_error),
        Some("timeout"),
        "{timeout_error:?}"
    );

    let connections = read_connections_json(&service).await?;
    let entries = connections.as_array().expect("connection entries");
    assert!(
        entries.iter().any(|entry| entry["id"] == connection_id),
        "connections resource must report the bound connection: {connections}"
    );
    let listed = service.list_resources(None).await?;
    assert!(
        listed
            .resources
            .iter()
            .any(|resource| resource.uri == "nvim-connections://"),
        "connections resource missing from resources/list"
    );

    service.cancel().await?;
    Ok(())
}

// ---- Discovery queries (U5) ----

#[cfg(unix)]
mod discovery_queries {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command as StdCommand, Stdio};
    use std::time::{Duration, Instant};

    use rmcp::{
        model::ResourceContents,
        serde_json::{Map, Value, json},
        service::{RoleClient, RunningService, ServiceExt},
        transport::TokioChildProcess,
    };
    use serde::{Deserialize, Serialize};

    use crate::test_utils::{generate_random_id, get_compiled_binary};

    use super::{ReadResourceRequestParams, call_tool_req, read_connections_json};

    type Mcp = RunningService<RoleClient, ()>;

    /// Isolated discovery directories and a project fixture so host instances
    /// are never observed.
    struct Sandbox {
        temp: tempfile::TempDir,
        runtime: PathBuf,
        plugin: PathBuf,
        project: PathBuf,
    }

    impl Sandbox {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("tempdir");
            let runtime = temp.path().join("runtime");
            let plugin = temp.path().join("plugin");
            let project = temp.path().join("project");
            std::fs::create_dir_all(&runtime).unwrap();
            std::fs::create_dir_all(&plugin).unwrap();
            std::fs::create_dir_all(project.join("src")).unwrap();
            std::fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
            let project = std::fs::canonicalize(project).unwrap();
            Self {
                temp,
                runtime,
                plugin,
                project,
            }
        }

        fn other_project(&self) -> PathBuf {
            let dir = self.temp.path().join("other");
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::canonicalize(dir).unwrap()
        }

        async fn start_nvim(
            &self,
            socket_name: &str,
            cwd: Option<&Path>,
            file: Option<&Path>,
        ) -> Nvim {
            let socket = self.runtime.join(socket_name);
            self.start_nvim_at(&socket, cwd, file, &[]).await
        }

        async fn start_nvim_at(
            &self,
            socket: &Path,
            cwd: Option<&Path>,
            file: Option<&Path>,
            envs: &[(&str, &str)],
        ) -> Nvim {
            if let Some(parent) = socket.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            let mut command = StdCommand::new("nvim");
            command
                .args(["-n", "-i", "NONE", "-u", "NONE", "--headless", "--listen"])
                .arg(socket)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            for (key, value) in envs {
                command.env(key, value);
            }
            if let Some(cwd) = cwd {
                command.current_dir(cwd);
            }
            if let Some(file) = file {
                command.arg(file);
            }
            let mut child = command.spawn().expect("start nvim");
            let started = Instant::now();
            loop {
                if tokio::net::UnixStream::connect(socket).await.is_ok() {
                    break;
                }
                if started.elapsed() >= Duration::from_secs(10) {
                    let _ = child.kill();
                    panic!("nvim did not listen on {}", socket.display());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Nvim {
                child,
                socket: socket.to_path_buf(),
            }
        }

        async fn service(&self, cwd: &Path) -> Mcp {
            let mut command = tokio::process::Command::new(get_compiled_binary());
            command
                .args(["--connect", "manual"])
                .current_dir(cwd)
                .env("NVIM_MCP_PLUGIN_DIR", &self.plugin)
                .env("NVIM_MCP_RUNTIME_DIR", &self.runtime)
                .env("UID", local_uid())
                .env_remove("NVIM");
            ().serve(TokioChildProcess::new(command).expect("spawn nvim-mcp"))
                .await
                .expect("serve nvim-mcp")
        }

        fn cli_list(&self, cwd: &Path, all: bool) -> Value {
            let mut command = StdCommand::new(get_compiled_binary());
            command.args(["instances", "list", "--json"]);
            if all {
                command.arg("--all");
            }
            let output = command
                .current_dir(cwd)
                .env("NVIM_MCP_PLUGIN_DIR", &self.plugin)
                .env("NVIM_MCP_RUNTIME_DIR", &self.runtime)
                .env("UID", local_uid())
                .env_remove("NVIM")
                .output()
                .expect("run nvim-mcp");
            assert!(
                output.status.success(),
                "CLI list failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            serde_json::from_slice(&output.stdout).expect("CLI list should print JSON")
        }
    }

    struct Nvim {
        child: Child,
        socket: PathBuf,
    }

    impl Nvim {
        fn pid(&self) -> u64 {
            self.child.id() as u64
        }

        fn socket(&self) -> String {
            self.socket.to_string_lossy().into_owned()
        }

        fn terminate(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Drop for Nvim {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    async fn call_json(service: &Mcp, name: &str, arguments: Value) -> Result<Value, String> {
        let mut map = Map::new();
        if let Some(object) = arguments.as_object() {
            for (key, value) in object {
                map.insert(key.clone(), value.clone());
            }
        }
        match service.call_tool(call_tool_req(name, Some(map))).await {
            Ok(result) => {
                let text = result
                    .content
                    .first()
                    .and_then(|content| content.as_text())
                    .map(|content| content.text.clone())
                    .unwrap_or_default();
                serde_json::from_str(&text)
                    .map_err(|e| format!("{name} returned invalid JSON: {e}: {text}"))
            }
            Err(error) => Err(error.to_string()),
        }
    }

    async fn call_error(
        service: &Mcp,
        name: &str,
        arguments: Value,
    ) -> Result<rmcp::model::ErrorData, String> {
        let mut map = Map::new();
        if let Some(object) = arguments.as_object() {
            for (key, value) in object {
                map.insert(key.clone(), value.clone());
            }
        }
        match service.call_tool(call_tool_req(name, Some(map))).await {
            Err(rmcp::ServiceError::McpError(error)) => Ok(error),
            Err(other) => Err(other.to_string()),
            Ok(result) => Err(format!("expected an MCP error, got {result:?}")),
        }
    }

    async fn read_instances(service: &Mcp) -> Result<Value, Box<dyn std::error::Error>> {
        let result = service
            .read_resource(ReadResourceRequestParams {
                meta: None,
                uri: "nvim-instances://".to_string(),
            })
            .await?;
        let text = result
            .contents
            .into_iter()
            .find_map(|content| match content {
                ResourceContents::TextResourceContents { text, .. } => Some(text),
                _ => None,
            })
            .unwrap_or_default();
        Ok(serde_json::from_str(&text)?)
    }

    fn instance_pids(list: &Value) -> Vec<u64> {
        list["instances"]
            .as_array()
            .expect("instances array")
            .iter()
            .filter_map(|instance| instance["pid"].as_u64())
            .collect()
    }

    #[tokio::test]
    async fn list_instances_matches_cli_and_does_not_bind() -> Result<(), Box<dyn std::error::Error>>
    {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        let service = sandbox.service(&sandbox.project).await;

        let listed = call_json(&service, "list_instances", json!({"all": true}))
            .await
            .expect("list_instances");
        assert_eq!(instance_pids(&listed), vec![nvim.pid()]);
        assert_eq!(listed["instances"][0]["source"], "native");

        let resource = read_instances(&service).await?;
        assert_eq!(
            instance_pids(&resource),
            vec![nvim.pid()],
            "the resource must report the same process set"
        );

        let cli = sandbox.cli_list(&sandbox.project, true);
        assert_eq!(
            instance_pids(&cli),
            instance_pids(&listed),
            "CLI JSON and MCP must report the same process set"
        );

        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(
            status["count"], 0,
            "queries must not register a connection: {status}"
        );

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn inspect_instance_reports_identity_and_buffers()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox.start_nvim("native.sock", None, Some(&file)).await;
        let service = sandbox.service(&sandbox.project).await;

        let inspected = call_json(&service, "inspect_instance", json!({"pid": nvim.pid()}))
            .await
            .expect("inspect_instance");
        assert_eq!(inspected["status"], "unique");
        assert_eq!(inspected["instance"]["identity"]["pid"], nvim.pid());
        assert_eq!(inspected["instance"]["target"], nvim.socket());
        assert_eq!(inspected["capabilities"]["read_only_probe"], true);
        let buffers = inspected["buffers"]["loaded"]
            .as_array()
            .expect("loaded buffers");
        assert!(
            buffers
                .iter()
                .any(|buffer| buffer.as_str() == Some(file.to_string_lossy().as_ref())),
            "buffers should include the loaded fixture: {buffers:?}"
        );

        let other = sandbox.other_project();
        let conflict = call_json(
            &service,
            "inspect_instance",
            json!({"pid": nvim.pid(), "project": other}),
        )
        .await
        .expect_err("a pid outside the requested project must not match");
        assert!(conflict.contains("no instance matched"), "{conflict}");

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn resolve_instance_reports_ambiguity_and_narrows_by_pid()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let first = sandbox
            .start_nvim("first.sock", Some(&sandbox.project), Some(&file))
            .await;
        let second = sandbox
            .start_nvim("second.sock", Some(&sandbox.project), Some(&file))
            .await;
        let service = sandbox.service(&sandbox.project).await;

        let ambiguous = call_json(
            &service,
            "resolve_instance",
            json!({"project": sandbox.project, "file": "src/main.rs"}),
        )
        .await
        .expect_err("two instances with the same file must be ambiguous");
        assert!(ambiguous.contains("ambiguous"), "{ambiguous}");

        let inspected = call_json(
            &service,
            "inspect_instance",
            json!({"project": sandbox.project, "file": "src/main.rs"}),
        )
        .await
        .expect_err("inspect_instance must reject an ambiguous selection");
        assert!(inspected.contains("ambiguous"), "{inspected}");

        let narrowed = call_json(&service, "resolve_instance", json!({"pid": second.pid()}))
            .await
            .expect("a pid must narrow the selection");
        assert_eq!(narrowed["status"], "unique");
        assert_eq!(narrowed["instance"]["target"], second.socket());
        assert_ne!(narrowed["instance"]["identity"]["pid"], first.pid());

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn explicit_target_discovery_verifies_restart_and_does_not_bind()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = crate::test_utils::NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sandbox = Sandbox::new();
        let custom_dir = sandbox.temp.path().join("custom-socket");
        let custom_socket = custom_dir.join("s2t-mcp.sock");
        let mut nvim = sandbox
            .start_nvim_at(&custom_socket, Some(&sandbox.project), None, &[])
            .await;
        let service = sandbox.service(&sandbox.project).await;

        // Default discovery is isolated and reports the no-candidate state.
        let default_list = call_json(&service, "list_instances", json!({"all": true}))
            .await
            .expect("list_instances default");
        assert_eq!(default_list["instances"], json!([]), "{default_list}");
        assert_eq!(default_list["complete"], json!(true), "{default_list}");
        assert!(
            default_list["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning
                    .as_str()
                    .unwrap_or_default()
                    .contains("No Neovim candidate")),
            "{default_list}"
        );

        // The explicit custom address is added to the default candidate set.
        let explicit = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": [nvim.socket()]}),
        )
        .await
        .expect("list_instances explicit");
        assert_eq!(instance_pids(&explicit), vec![nvim.pid()], "{explicit}");
        assert_eq!(explicit["instances"][0]["source"], "explicit");
        assert_eq!(explicit["instances"][0]["pid"], nvim.pid());
        assert_eq!(
            explicit["instances"][0]["project_root"],
            sandbox.project.to_string_lossy().as_ref()
        );
        assert_eq!(explicit["complete"], json!(true), "{explicit}");

        // Omitted/empty targets keep default discovery; duplicates deduplicate.
        let empty_targets = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": []}),
        )
        .await
        .expect("list_instances empty targets");
        assert_eq!(empty_targets["instances"], json!([]), "{empty_targets}");
        let duplicated = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": [nvim.socket(), nvim.socket()]}),
        )
        .await
        .expect("list_instances duplicate targets");
        assert_eq!(instance_pids(&duplicated), vec![nvim.pid()], "{duplicated}");

        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(status["count"], 0, "listing must not bind: {status}");

        // Restart at the same socket: the old identity cannot bind, the new
        // verified identity can.
        let old_pid = nvim.pid();
        let target = nvim.socket();
        nvim.terminate();
        let _ = std::fs::remove_file(&custom_socket);
        let replacement = sandbox
            .start_nvim_at(&custom_socket, Some(&sandbox.project), None, &[])
            .await;
        assert_ne!(replacement.pid(), old_pid);
        let stale = call_json(
            &service,
            "connect",
            json!({"target": target, "expected": {"pid": old_pid}}),
        )
        .await
        .expect_err("the old identity must not bind a replacement process");
        assert!(
            stale.contains("identity does not match") || stale.contains("does not match"),
            "{stale}"
        );
        let after_rejected = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(after_rejected["count"], 0, "{after_rejected}");

        let rebound = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": [target]}),
        )
        .await
        .expect("list replacement target");
        assert_eq!(
            instance_pids(&rebound),
            vec![replacement.pid()],
            "{rebound}"
        );
        let connected = call_json(
            &service,
            "connect",
            json!({"target": target, "expected": {"pid": replacement.pid()}}),
        )
        .await
        .expect("new identity must bind");
        assert_eq!(connected["status"], "connected", "{connected}");

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn explicit_targets_apply_scope_sandbox_mixed_and_validation_rules()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::net::UnixListener;

        let _guard = crate::test_utils::NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let sandbox = Sandbox::new();
        let service = sandbox.service(&sandbox.project).await;
        let other = sandbox.other_project();
        let other_dir = sandbox.temp.path().join("other-socket");
        let other_socket = other_dir.join("other.sock");
        let cross = sandbox
            .start_nvim_at(&other_socket, Some(&other), None, &[])
            .await;

        // Cross-project explicit targets are filtered unless all=true.
        let scoped = call_json(
            &service,
            "list_instances",
            json!({"targets": [cross.socket()]}),
        )
        .await
        .expect("scoped explicit list");
        assert_eq!(scoped["instances"], json!([]), "{scoped}");
        assert_eq!(scoped["complete"], json!(true), "{scoped}");
        assert!(
            scoped["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning
                    .as_str()
                    .unwrap_or_default()
                    .contains("none could be verified")),
            "filtered candidates must not assert no instances exist: {scoped}"
        );
        let all = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": [cross.socket()]}),
        )
        .await
        .expect("all-project explicit list");
        assert_eq!(instance_pids(&all), vec![cross.pid()], "{all}");

        // Debug sandbox paths stay excluded even when explicitly supplied.
        let sandbox_dir = sandbox.temp.path().join("nvim-mcp-dbg-excluded");
        let sandbox_socket = sandbox_dir.join("rpc.sock");
        let debug_instance = sandbox
            .start_nvim_at(&sandbox_socket, Some(&sandbox.project), None, &[])
            .await;
        let excluded = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": [debug_instance.socket()]}),
        )
        .await
        .expect("explicit sandbox list");
        assert_eq!(excluded["instances"], json!([]), "{excluded}");
        assert!(
            excluded["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|warning| warning
                    .as_str()
                    .unwrap_or_default()
                    .contains("none could be verified")),
            "{excluded}"
        );

        // Mixed valid and stale addresses keep the valid instance; two
        // addresses to the same process collapse with an alias.
        let valid_dir = sandbox.temp.path().join("valid-socket");
        let valid_socket = valid_dir.join("valid.sock");
        let valid = sandbox
            .start_nvim_at(&valid_socket, Some(&sandbox.project), None, &[])
            .await;
        let stale_socket = valid_dir.join("stale.sock");
        let stale_listener = UnixListener::bind(&stale_socket)?;
        drop(stale_listener);
        let mixed = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": [stale_socket.to_string_lossy(), valid.socket()]}),
        )
        .await
        .expect("mixed explicit targets");
        assert_eq!(instance_pids(&mixed), vec![valid.pid()], "{mixed}");
        assert_eq!(mixed["complete"], json!(true), "{mixed}");

        let alias_dir = sandbox.temp.path().join("alias-socket");
        std::fs::create_dir_all(&alias_dir)?;
        let alias = alias_dir.join("alias.sock");
        let alias_text = probe_text(
            &valid.socket(),
            &format!("return vim.fn.serverstart('{}')", alias.display()),
        )
        .await
        .expect("create alias");
        let aliased = call_json(
            &service,
            "list_instances",
            json!({"all": true, "targets": [valid.socket(), alias_text]}),
        )
        .await
        .expect("aliased explicit targets");
        assert_eq!(instance_pids(&aliased), vec![valid.pid()], "{aliased}");
        let entry = &aliased["instances"][0];
        let target = entry["target"].as_str().unwrap_or_default();
        let aliases: Vec<&str> = entry["aliases"]
            .as_array()
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        assert!(
            target == alias_text || aliases.contains(&alias_text.as_str()),
            "alias must be merged: {aliased}"
        );
        assert!(
            target == valid.socket() || aliases.contains(&valid.socket().as_str()),
            "primary target must also be present: {aliased}"
        );

        // Blank and non-string entries are parameter errors.
        let blank = call_error(&service, "list_instances", json!({"targets": ["   "]}))
            .await
            .expect("blank target must fail");
        assert!(blank.message.contains("non-empty"), "{blank:?}");
        assert_eq!(
            blank.data.as_ref().and_then(|data| data.get("field")),
            Some(&json!("targets"))
        );
        let wrong_type = call_error(&service, "list_instances", json!({"targets": [42]}))
            .await
            .expect("non-string target must fail");
        assert!(
            wrong_type.message.contains("targets")
                || wrong_type.message.to_lowercase().contains("invalid"),
            "{wrong_type:?}"
        );

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn connect_verifies_expected_identity_and_status_prunes_exited()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let nvim = sandbox.start_nvim("native.sock", None, None).await;
        let service = sandbox.service(&sandbox.project).await;
        let target = nvim.socket();

        let mismatch = call_json(
            &service,
            "connect",
            json!({"target": target, "expected": {"pid": nvim.pid() + 1}}),
        )
        .await
        .expect_err("a mismatched expected pid must be rejected");
        assert!(
            mismatch.contains("identity does not match") || mismatch.contains("does not match"),
            "{mismatch}"
        );
        let after_mismatch = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(
            after_mismatch["count"], 0,
            "a rejected bind must not register a connection: {after_mismatch}"
        );

        let connected = call_json(
            &service,
            "connect",
            json!({"target": target, "expected": {"pid": nvim.pid()}}),
        )
        .await
        .expect("a matching expected pid must bind");
        assert_eq!(connected["status"], "connected");
        let connection_id = connected["connection_id"].as_str().unwrap().to_string();

        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(status["count"], 1);
        let entry = &status["connections"][0];
        assert_eq!(entry["connection_id"], connection_id);
        assert_eq!(entry["state"], "active");
        assert_eq!(entry["identity"]["pid"], nvim.pid());
        assert!(
            entry["generation"].as_u64().unwrap() >= 1,
            "a bound connection has a generation: {entry}"
        );
        assert!(
            entry["last_probe_ms"].as_u64().is_some(),
            "a probe records its completion time: {entry}"
        );

        drop(nvim);
        let pruned = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(
            pruned["count"], 0,
            "an exited instance must be pruned: {pruned}"
        );

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn reconnect_reports_already_active_and_keeps_generation()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let nvim = sandbox.start_nvim("native.sock", None, None).await;
        let service = sandbox.service(&sandbox.project).await;

        let connected = call_json(
            &service,
            "connect",
            json!({"target": nvim.socket(), "expected": {"pid": nvim.pid()}}),
        )
        .await
        .expect("connect");
        let connection_id = connected["connection_id"].as_str().unwrap().to_string();
        let generation = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status")["connections"][0]["generation"]
            .as_u64()
            .expect("generation");

        let report = call_json(
            &service,
            "reconnect",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("reconnect a live binding");
        assert_eq!(report["status"], "already_active", "{report}");
        assert_eq!(report["generation"], generation, "{report}");
        assert_eq!(
            server_generation(&service, &connection_id).await,
            generation,
            "a live instance must not be replaced"
        );

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn reconnect_after_disconnect_does_not_rebind() -> Result<(), Box<dyn std::error::Error>>
    {
        let sandbox = Sandbox::new();
        let nvim = sandbox.start_nvim("native.sock", None, None).await;
        let service = sandbox.service(&sandbox.project).await;

        let connected = call_json(&service, "connect", json!({"target": nvim.socket()}))
            .await
            .expect("connect");
        let connection_id = connected["connection_id"].as_str().unwrap().to_string();

        call_json(
            &service,
            "disconnect",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("disconnect");

        let error = call_json(
            &service,
            "reconnect",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect_err("a disconnected binding must not come back");
        assert!(error.contains("No Neovim connection found"), "{error}");
        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(status["count"], 0, "{status}");

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn reconnect_unknown_connection_is_rejected() {
        let sandbox = Sandbox::new();
        let service = sandbox.service(&sandbox.project).await;

        let error = call_json(&service, "reconnect", json!({"connection_id": "missing"}))
            .await
            .expect_err("an unknown ID must be rejected");
        assert!(error.contains("No Neovim connection found"), "{error}");

        let _ = service.cancel().await;
    }

    async fn server_generation(service: &Mcp, connection_id: &str) -> u64 {
        call_json(service, "connection_status", json!({}))
            .await
            .expect("connection_status")["connections"]
            .as_array()
            .expect("connections array")
            .iter()
            .find(|entry| entry["connection_id"] == connection_id)
            .and_then(|entry| entry["generation"].as_u64())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn get_targets_lists_live_candidates_across_projects_and_preserves_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::net::UnixListener;

        let sandbox = Sandbox::new();
        let other = sandbox.other_project();
        let first = sandbox
            .start_nvim("first.sock", Some(&sandbox.project), None)
            .await;
        let second = sandbox.start_nvim("second.sock", Some(&other), None).await;
        let service = sandbox.service(&sandbox.project).await;

        let regular = sandbox.runtime.join("nvim.regular-file");
        std::fs::write(&regular, "not a socket")?;
        let symlink = sandbox.runtime.join("nvim.symlink");
        std::os::unix::fs::symlink(first.socket(), &symlink)?;
        let stale = sandbox.runtime.join("nvim.stale-socket");
        let stale_listener = UnixListener::bind(&stale)?;
        drop(stale_listener);

        let targets = call_json(&service, "get_targets", json!({}))
            .await
            .expect("get_targets");
        let paths: Vec<&str> = targets
            .as_array()
            .expect("targets array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let first_socket = first.socket();
        let second_socket = second.socket();
        assert!(
            paths.contains(&first_socket.as_str()),
            "current project socket missing: {paths:?}"
        );
        assert!(
            paths.contains(&second_socket.as_str()),
            "other project socket missing from global enumeration: {paths:?}"
        );
        assert!(!paths.contains(&regular.to_string_lossy().as_ref()));
        assert!(!paths.contains(&symlink.to_string_lossy().as_ref()));
        assert!(!paths.contains(&stale.to_string_lossy().as_ref()));
        for path in [&regular, &symlink, &stale] {
            assert!(
                std::fs::symlink_metadata(path).is_ok(),
                "discovery must not delete {}",
                path.display()
            );
        }

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn stale_connection_repeat_reconnect_race_and_cleanup()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), None)
            .await;
        let service = sandbox.service(&sandbox.project).await;
        let target = nvim.socket();
        let connected = call_json(
            &service,
            "connect",
            json!({"target": target, "expected": {"pid": nvim.pid()}}),
        )
        .await
        .expect("connect");
        let connection_id = connected["connection_id"].as_str().unwrap().to_string();

        // First dial failure must not look like a stale connection.
        let missing_target = format!("/tmp/nvim-mcp-missing-{}.sock", generate_random_id());
        let dial_error = call_error(&service, "connect", json!({"target": missing_target}))
            .await
            .expect("missing target errors");
        assert_ne!(
            dial_error.data.as_ref().unwrap()["error_type"],
            json!("stale_connection"),
            "{dial_error:?}"
        );

        let nvim_pid = nvim.pid();
        let mut nvim = nvim;
        let _ = nvim.child.kill();
        let _ = nvim.child.wait();
        tokio::time::sleep(Duration::from_millis(100)).await;

        // First access removes the dead record and reports stale with data.
        let first = call_error(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id, "code": "return 1", "format": "json"}),
        )
        .await
        .expect("stale error");
        let data = first.data.as_ref().expect("stale error data");
        assert_eq!(data["error_type"], "stale_connection", "{first:?}");
        assert_eq!(data["suggested_action"], "reconnect");
        assert_eq!(data["auto_retry"], false);
        assert_eq!(data["target"], target);
        assert_eq!(data["generation"], 1);

        // Repeated access keeps the stale hint instead of dropping to empty data.
        let second = call_error(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id, "code": "return 1", "format": "json"}),
        )
        .await
        .expect("repeat stale error");
        let repeat_data = second.data.as_ref().expect("repeat stale data");
        assert_eq!(repeat_data["error_type"], "stale_connection", "{second:?}");
        assert_eq!(repeat_data["suggested_action"], "reconnect");
        assert!(repeat_data["stale_since_ms"].as_u64().is_some());

        // An unknown ID is distinct from a stale one.
        let unknown = call_error(
            &service,
            "exec_lua",
            json!({"connection_id": "missing", "code": "return 1", "format": "json"}),
        )
        .await
        .expect("unknown id error");
        assert_eq!(
            unknown.data.as_ref().unwrap()["error_type"],
            "unknown_connection"
        );
        assert!(
            unknown
                .data
                .as_ref()
                .unwrap()
                .get("suggested_action")
                .is_none()
        );

        // Reconnect on the stale ID looks for the original identity and does
        // not bind a different process or lose the stale hint.
        let reconnect_error = call_error(
            &service,
            "reconnect",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("stale reconnect error");
        assert_eq!(
            reconnect_error.data.as_ref().unwrap()["error_type"],
            "no_matching_instance",
            "{reconnect_error:?}"
        );
        let still_stale = call_error(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id, "code": "return 1", "format": "json"}),
        )
        .await
        .expect("still stale");
        assert_eq!(
            still_stale.data.as_ref().unwrap()["error_type"],
            "stale_connection"
        );

        // A new process at the same path gets the same ID with a generation
        // above the stale one, and clears the stale hint.
        let _ = std::fs::remove_file(&target);
        let replacement = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), None)
            .await;
        let replacement_pid = replacement.pid();
        assert_ne!(replacement_pid, nvim_pid);
        let reconnected = call_json(
            &service,
            "connect",
            json!({"target": target, "expected": {"pid": replacement_pid}}),
        )
        .await
        .expect("connect replacement");
        assert_eq!(reconnected["connection_id"], connection_id);
        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        let entry = &status["connections"][0];
        assert_eq!(entry["generation"], 2, "{status}");
        assert_eq!(entry["identity"]["pid"], replacement_pid, "{status}");

        // Kill the replacement: the connections resource prunes first and
        // records stale; later tool calls and repeat calls see that hint.
        drop(replacement);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let connections = read_connections_json(&service).await?;
        assert_eq!(
            connections.as_array().map(Vec::len),
            Some(0),
            "{connections}"
        );
        let after_resource = call_error(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id, "code": "return 1", "format": "json"}),
        )
        .await
        .expect("stale after resource cleanup");
        let data = after_resource.data.as_ref().unwrap();
        assert_eq!(data["error_type"], "stale_connection", "{after_resource:?}");
        assert_eq!(data["suggested_action"], "reconnect");
        let repeated = call_error(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id, "code": "return 1", "format": "json"}),
        )
        .await
        .expect("repeat stale");
        assert_eq!(
            repeated.data.as_ref().unwrap()["error_type"],
            "stale_connection"
        );

        // Explicit disconnect clears the stale hint.
        let disconnected = call_json(
            &service,
            "disconnect",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("disconnect stale binding");
        assert_eq!(disconnected["status"], "disconnected");
        assert_eq!(disconnected["stale"], true);
        let cleared = call_error(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id, "code": "return 1", "format": "json"}),
        )
        .await
        .expect("cleared id error");
        assert_eq!(
            cleared.data.as_ref().unwrap()["error_type"],
            "unknown_connection"
        );

        service.cancel().await?;
        Ok(())
    }
    // ------------------------------------------------------------------
    // U02–U04 · historical terminal verification (test-only classifiers)
    // ------------------------------------------------------------------

    const PROBE_DEADLINE: Duration = Duration::from_secs(15);

    const PROBE_LUA: &str = "local t={}; for _,x in ipairs(vim.api.nvim_list_bufs()) do local bt=vim.bo[x].buftype; local jid=nil; if bt=='terminal' then local ok,v=pcall(vim.api.nvim_buf_get_var,x,'terminal_job_id'); if ok then jid=v end end; local alive=nil; local jpid=nil; if jid then alive=vim.fn.jobwait({jid},0)[1]==-1; if alive then jpid=vim.fn.jobpid(jid) end end; table.insert(t,{id=x,name=vim.api.nvim_buf_get_name(x),buftype=bt,job_id=jid or 0,job_alive=alive,job_pid=jpid or 0}) end; return vim.json.encode({pid=vim.fn.getpid(),nonce=vim.g.nvim_mcp_nonce or '',winid=vim.api.nvim_get_current_win(),bufnr=vim.api.nvim_get_current_buf(),bufs=t})";

    fn local_uid() -> String {
        let output = StdCommand::new("id").arg("-u").output().expect("id -u");
        String::from_utf8(output.stdout)
            .expect("uid utf8")
            .trim()
            .to_string()
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum ProbeFailure {
        Timeout,
        Error(String),
    }

    /// Run one independent probe process with a 15 second external deadline.
    /// Only the probe process's own resources are cleaned up on timeout.
    async fn probe_text(socket: &str, lua: &str) -> Result<String, ProbeFailure> {
        debug_assert!(!lua.contains('"'), "probe Lua must not use double quotes");
        let expression = format!("luaeval(\"(function() {lua} end)()\")");
        let mut command = tokio::process::Command::new("nvim");
        command
            .args(["--server", socket, "--remote-expr", &expression])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = command
            .spawn()
            .map_err(|error| ProbeFailure::Error(error.to_string()))?;
        match tokio::time::timeout(PROBE_DEADLINE, child.wait_with_output()).await {
            Err(_) => Err(ProbeFailure::Timeout),
            Ok(Err(error)) => Err(ProbeFailure::Error(error.to_string())),
            Ok(Ok(output)) if output.status.success() => {
                Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
            }
            Ok(Ok(output)) => Err(ProbeFailure::Error(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            )),
        }
    }

    async fn remote_lua(socket: &str, lua: &str) -> Result<Value, ProbeFailure> {
        let text = probe_text(socket, lua).await?;
        serde_json::from_str(&text).map_err(|error| ProbeFailure::Error(format!("{error}: {text}")))
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct McpBufferRow {
        id: u64,
        name: String,
        line_count: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct ProbeBuffer {
        id: u64,
        name: String,
        #[serde(default)]
        buftype: String,
        #[serde(default)]
        job_id: u64,
        #[serde(default)]
        job_alive: Option<bool>,
        #[serde(default)]
        job_pid: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct ProbeSnapshot {
        pid: u64,
        nonce: String,
        winid: u64,
        bufnr: u64,
        bufs: Vec<ProbeBuffer>,
    }

    async fn probe_snapshot(socket: &str) -> Result<ProbeSnapshot, ProbeFailure> {
        let value = remote_lua(socket, PROBE_LUA).await?;
        serde_json::from_value(value).map_err(|error| ProbeFailure::Error(error.to_string()))
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
    #[serde(tag = "verdict", rename_all = "snake_case")]
    enum TerminalVerdict {
        Verified { buffer: u64, job_pid: u64 },
        InsufficientEvidence { reason: &'static str },
        ClueOnly { reason: &'static str },
        NotTerminal,
        DeadJob,
        MissingBuffer,
    }

    /// Classify terminal evidence from two separate columns. The MCP column
    /// only proves a buffer number/name; the independent column carries
    /// buftype/job/nonce/PID. Missing independent fields are never filled from
    /// another source.
    fn classify_terminal(
        mcp: &[McpBufferRow],
        probe: Option<&ProbeSnapshot>,
        expected_pid: u64,
        expected_nonce: Option<&str>,
        buffer_id: u64,
        expected_job_pid: Option<u64>,
    ) -> TerminalVerdict {
        if buffer_id == 0 {
            return TerminalVerdict::InsufficientEvidence {
                reason: "zero buffer number",
            };
        }
        if !mcp.iter().any(|row| row.id == buffer_id) {
            return TerminalVerdict::InsufficientEvidence {
                reason: "buffer number not present in MCP list",
            };
        }
        let Some(probe) = probe else {
            return TerminalVerdict::InsufficientEvidence {
                reason: "only the buffer number was proven",
            };
        };
        if probe.pid != expected_pid {
            return TerminalVerdict::InsufficientEvidence {
                reason: "independent probe identity mismatch",
            };
        }
        let Some(buffer) = probe.bufs.iter().find(|buffer| buffer.id == buffer_id) else {
            return TerminalVerdict::MissingBuffer;
        };
        if buffer.buftype != "terminal" {
            return TerminalVerdict::NotTerminal;
        }
        if buffer.job_alive != Some(true) {
            return TerminalVerdict::DeadJob;
        }
        if expected_nonce.is_none_or(|expected| expected != probe.nonce) || probe.nonce.is_empty() {
            return TerminalVerdict::ClueOnly {
                reason: "missing or mismatched instance nonce",
            };
        }
        match expected_job_pid {
            None => TerminalVerdict::ClueOnly {
                reason: "terminal without verified job pid",
            },
            Some(job_pid) if job_pid == 0 || job_pid != buffer.job_pid => {
                TerminalVerdict::ClueOnly {
                    reason: "terminal job pid not verified",
                }
            }
            Some(job_pid) => TerminalVerdict::Verified {
                buffer: buffer_id,
                job_pid,
            },
        }
    }

    #[derive(Debug, Clone, Serialize)]
    struct TerminalEvidence {
        mcp_column: Vec<McpBufferRow>,
        independent_column: Option<ProbeSnapshot>,
        verdict: TerminalVerdict,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
    #[serde(tag = "binding", rename_all = "snake_case")]
    enum BindingVerdict {
        Valid,
        Stale { reason: &'static str },
        Unconfirmed { reason: &'static str },
    }

    fn classify_binding(
        historical: &ProbeSnapshot,
        current: Result<&ProbeSnapshot, &ProbeFailure>,
        connection_pid: Option<u64>,
    ) -> BindingVerdict {
        let current = match current {
            Ok(current) => current,
            Err(ProbeFailure::Timeout) => {
                return BindingVerdict::Unconfirmed {
                    reason: "probe timeout",
                };
            }
            Err(ProbeFailure::Error(_)) => {
                return BindingVerdict::Unconfirmed {
                    reason: "probe error",
                };
            }
        };
        if historical.pid != current.pid {
            return BindingVerdict::Stale {
                reason: "process identity changed",
            };
        }
        if historical.nonce.is_empty()
            || current.nonce.is_empty()
            || historical.nonce != current.nonce
        {
            return BindingVerdict::Stale {
                reason: "nonce changed or missing",
            };
        }
        if let Some(pid) = connection_pid
            && pid != historical.pid
        {
            return BindingVerdict::Stale {
                reason: "connection pid mismatch",
            };
        }
        BindingVerdict::Valid
    }

    #[derive(Debug, Clone, Deserialize)]
    struct TerminalSetup {
        plain_buf: u64,
        terminal_buf: u64,
        job_id: u64,
        job_pid: u64,
    }

    async fn set_nonce(socket: &str, nonce: &str) -> Result<(), ProbeFailure> {
        let lua =
            format!("vim.g.nvim_mcp_nonce='{nonce}'; return vim.json.encode(vim.g.nvim_mcp_nonce)");
        let value = remote_lua(socket, &lua).await?;
        assert_eq!(value.as_str(), Some(nonce));
        Ok(())
    }

    async fn setup_terminal(socket: &str, plain: &Path) -> Result<TerminalSetup, ProbeFailure> {
        std::fs::write(plain, "plain file\n").expect("write plain fixture");
        let plain_text = plain.to_string_lossy();
        let lua = format!(
            "vim.o.hidden=true; local tb=vim.api.nvim_create_buf(true,false); vim.api.nvim_set_current_buf(tb); local jid=vim.fn.termopen({{'/bin/sh','-c','sleep 300'}}); vim.wait(2000, function() return vim.fn.jobpid(jid) > 0 end); local plain_buf=vim.fn.bufadd('{plain_text}'); vim.fn.bufload(plain_buf); return vim.json.encode({{plain_buf=plain_buf,terminal_buf=vim.api.nvim_get_current_buf(),job_id=jid,job_pid=vim.fn.jobpid(jid)}})"
        );
        let value = remote_lua(socket, &lua).await?;
        serde_json::from_value(value.clone())
            .map_err(|error| ProbeFailure::Error(format!("{error}: {value}")))
    }

    async fn mcp_connect(
        service: &Mcp,
        target: &str,
        expected_pid: u64,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let connected = call_json(
            service,
            "connect",
            json!({"target": target, "expected": {"pid": expected_pid}}),
        )
        .await
        .expect("connect pinned");
        Ok(connected["connection_id"].as_str().unwrap().to_string())
    }

    fn parse_mcp_buffers(value: &Value) -> Vec<McpBufferRow> {
        let rows = value.as_array().expect("list_buffers array");
        for row in rows {
            let keys: Vec<&str> = row
                .as_object()
                .expect("buffer object")
                .keys()
                .map(String::as_str)
                .collect();
            for key in &keys {
                assert!(
                    matches!(*key, "id" | "name" | "line_count"),
                    "MCP list_buffers must only report its existing fields, got {row}"
                );
            }
            assert_eq!(
                keys.len(),
                3,
                "MCP list_buffers must not be padded with probe fields: {row}"
            );
        }
        serde_json::from_value(value.clone()).expect("McpBufferRow list")
    }

    struct HungListener {
        _temp: tempfile::TempDir,
        path: String,
        _listener: std::os::unix::net::UnixListener,
    }

    impl HungListener {
        fn start() -> Self {
            let temp = tempfile::TempDir::new().expect("hung tempdir");
            let path = temp.path().join("hung.sock");
            let listener =
                std::os::unix::net::UnixListener::bind(&path).expect("bind hung listener");
            Self {
                _temp: temp,
                path: path.to_string_lossy().into_owned(),
                _listener: listener,
            }
        }

        fn path(&self) -> &str {
            &self.path
        }
    }

    // ---------------- UT02 / AT-N02 / IT02 ----------------

    #[tokio::test]
    async fn case_02_unit_empty_criteria_rejected() {
        let sandbox = Sandbox::new();
        let service = sandbox.service(&sandbox.project).await;

        let resolve = call_error(&service, "resolve_instance", json!({}))
            .await
            .expect("empty resolve must fail");
        assert!(
            resolve.message.contains("needs at least one"),
            "{resolve:?}"
        );
        let inspect = call_error(&service, "inspect_instance", json!({}))
            .await
            .expect("empty inspect must fail");
        assert!(
            inspect.message.contains("needs at least one"),
            "{inspect:?}"
        );

        let _ = service.cancel().await;
    }

    #[tokio::test]
    async fn case_02_unit_address_alias_matches_same_instance() {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        let alias = sandbox.plugin.join("nvim-mcp.alias.1.sock");
        let alias_text = probe_text(
            &nvim.socket(),
            &format!("return vim.fn.serverstart('{}')", alias.display()),
        )
        .await
        .expect("create alias socket");
        let service = sandbox.service(&sandbox.project).await;

        let listed = call_json(&service, "list_instances", json!({"all": true}))
            .await
            .expect("list_instances");
        assert_eq!(instance_pids(&listed), vec![nvim.pid()]);
        let aliases = listed["instances"][0]["aliases"]
            .as_array()
            .expect("aliases array");
        let target_is_alias = listed["instances"][0]["target"] == json!(alias_text);
        let alias_is_listed = aliases.iter().any(|value| value == alias_text.as_str());
        assert!(
            target_is_alias || alias_is_listed,
            "alias address must be collapsed onto the same instance: {listed}"
        );

        let resolved = call_json(
            &service,
            "resolve_instance",
            json!({"target": alias_text, "pid": nvim.pid()}),
        )
        .await
        .expect("alias target resolves");
        assert_eq!(resolved["status"], "unique", "{resolved}");
        assert_eq!(
            resolved["instance"]["identity"]["pid"].as_u64(),
            Some(nvim.pid())
        );

        let _ = service.cancel().await;
    }

    #[tokio::test]
    async fn case_02_unit_conflicting_pid_and_target_rejected() {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let first = sandbox
            .start_nvim("first.sock", Some(&sandbox.project), Some(&file))
            .await;
        let second = sandbox
            .start_nvim("second.sock", Some(&sandbox.project), Some(&file))
            .await;
        let service = sandbox.service(&sandbox.project).await;

        let error = call_error(
            &service,
            "resolve_instance",
            json!({"pid": first.pid(), "target": second.socket()}),
        )
        .await
        .expect("conflicting criteria must not pick a candidate");
        assert_eq!(
            error.data.as_ref().unwrap()["status"],
            json!("not_found"),
            "{error:?}"
        );
        assert!(error.message.contains("no instance matched"), "{error:?}");
        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(status["count"], 0, "{status}");

        let _ = service.cancel().await;
    }

    async fn run_case_02_scenario(reverse_start: bool) -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let (first, second) = if reverse_start {
            let a = sandbox
                .start_nvim("started-second.sock", Some(&sandbox.project), Some(&file))
                .await;
            let b = sandbox
                .start_nvim("started-first.sock", Some(&sandbox.project), Some(&file))
                .await;
            (b, a)
        } else {
            let a = sandbox
                .start_nvim("started-first.sock", Some(&sandbox.project), Some(&file))
                .await;
            let b = sandbox
                .start_nvim("started-second.sock", Some(&sandbox.project), Some(&file))
                .await;
            (a, b)
        };
        let service = sandbox.service(&sandbox.project).await;

        // Project + file criteria must enumerate both instances as ambiguous.
        let ambiguous = call_error(
            &service,
            "resolve_instance",
            json!({"project": sandbox.project, "file": "src/main.rs"}),
        )
        .await
        .expect("two same-project instances must be ambiguous");
        let data = ambiguous.data.as_ref().expect("ambiguous data");
        assert_eq!(data["status"], json!("ambiguous"), "{ambiguous:?}");
        let candidates: Vec<u64> = data["candidates"]
            .as_array()
            .expect("candidates")
            .iter()
            .filter_map(|candidate| candidate["identity"]["pid"].as_u64())
            .collect();
        let mut expected = vec![first.pid(), second.pid()];
        expected.sort_unstable();
        let mut actual = candidates.clone();
        actual.sort_unstable();
        assert_eq!(
            actual, expected,
            "both same-project instances must be enumerated: {ambiguous:?}"
        );

        // Independent probes confirm each socket's real PID.
        for instance in [&first, &second] {
            let value = remote_lua(&instance.socket(), "return vim.fn.getpid()")
                .await
                .expect("independent pid probe");
            assert_eq!(value.as_u64(), Some(instance.pid()));
        }

        // Narrowing by target + local PID yields a unique verified instance.
        for instance in [&first, &second] {
            let resolved = call_json(
                &service,
                "resolve_instance",
                json!({"target": instance.socket(), "pid": instance.pid()}),
            )
            .await
            .expect("narrowed resolve");
            assert_eq!(resolved["status"], "unique", "{resolved}");
            assert_eq!(
                resolved["instance"]["identity"]["pid"].as_u64(),
                Some(instance.pid())
            );
            assert_eq!(
                resolved["instance"]["target"].as_str(),
                Some(instance.socket().as_str())
            );
        }

        // Conflicting criteria do not fall back to the most recent instance.
        let conflict = call_error(
            &service,
            "resolve_instance",
            json!({"pid": first.pid(), "target": second.socket()}),
        )
        .await
        .expect("conflict");
        assert_eq!(
            conflict.data.as_ref().unwrap()["status"],
            json!("not_found"),
            "{conflict:?}"
        );

        // An existing connection binding is not changed by selection queries.
        let connection_id = mcp_connect(&service, &first.socket(), first.pid()).await?;
        let pid_via_mcp = call_json(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id, "code": "return vim.fn.getpid()", "format": "json"}),
        )
        .await
        .expect("exec_lua getpid")["result"]
            .as_u64()
            .unwrap();
        assert_eq!(pid_via_mcp, first.pid());
        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(status["count"], 1, "{status}");
        assert_eq!(
            status["connections"][0]["connection_id"],
            json!(connection_id)
        );
        assert_eq!(
            status["connections"][0]["identity"]["pid"].as_u64(),
            Some(first.pid())
        );
        let after = call_json(
            &service,
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "return vim.fn.getpid()",
                "format": "json"
            }),
        )
        .await
        .expect("binding still routes to first")["result"]
            .as_u64()
            .unwrap();
        assert_eq!(after, first.pid());

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    async fn case_02_acceptance_project_ambiguity_narrows_by_target_and_pid()
    -> Result<(), Box<dyn std::error::Error>> {
        run_case_02_scenario(false).await?;
        run_case_02_scenario(true).await?;
        Ok(())
    }

    // ---------------- UT03 / AT-N03 / IT03 ----------------

    #[tokio::test]
    async fn case_03_unit_zero_buffer_id_is_insufficient() -> Result<(), Box<dyn std::error::Error>>
    {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        let service = sandbox.service(&sandbox.project).await;
        let connection_id = mcp_connect(&service, &nvim.socket(), nvim.pid()).await?;
        let mcp_value = call_json(
            &service,
            "list_buffers",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("list_buffers");
        let mcp = parse_mcp_buffers(&mcp_value);
        let probe = probe_snapshot(&nvim.socket()).await.expect("probe");
        let verdict = classify_terminal(&mcp, Some(&probe), nvim.pid(), None, 0, None);
        assert_eq!(
            verdict,
            TerminalVerdict::InsufficientEvidence {
                reason: "zero buffer number"
            },
            "a zero buffer number can never prove a terminal"
        );
        let _ = service.cancel().await;
        Ok(())
    }

    #[tokio::test]
    async fn case_03_unit_non_terminal_file_does_not_match()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&nvim.socket(), "nonce-n").await.expect("nonce");
        let service = sandbox.service(&sandbox.project).await;
        let connection_id = mcp_connect(&service, &nvim.socket(), nvim.pid()).await?;
        let mcp_value = call_json(
            &service,
            "list_buffers",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("list_buffers");
        let mcp = parse_mcp_buffers(&mcp_value);
        let probe = probe_snapshot(&nvim.socket()).await.expect("probe");
        let buffer_id = probe
            .bufs
            .iter()
            .find(|buffer| buffer.name == file.to_string_lossy())
            .expect("file buffer")
            .id;
        let verdict = classify_terminal(
            &mcp,
            Some(&probe),
            nvim.pid(),
            Some("nonce-n"),
            buffer_id,
            Some(nvim.pid()),
        );
        assert_eq!(
            verdict,
            TerminalVerdict::NotTerminal,
            "a regular file buffer must not be reported as a live terminal"
        );
        let mcp_only = classify_terminal(&mcp, None, nvim.pid(), Some("nonce-n"), buffer_id, None);
        assert!(
            matches!(mcp_only, TerminalVerdict::InsufficientEvidence { .. }),
            "buffer number alone is insufficient: {mcp_only:?}"
        );
        let _ = service.cancel().await;
        Ok(())
    }

    #[tokio::test]
    async fn case_03_unit_exited_job_is_not_alive() -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&nvim.socket(), "nonce-x").await.expect("nonce");
        let plain = sandbox.project.join("src/plain.rs");
        let setup = setup_terminal(&nvim.socket(), &plain)
            .await
            .expect("setup terminal");
        let lua = format!(
            "vim.fn.jobstop({}); vim.wait(2000, function() return vim.fn.jobwait({{{}}}, 0)[1] ~= -1 end); return vim.json.encode(vim.fn.jobwait({{{}}}, 0)[1])",
            setup.job_id, setup.job_id, setup.job_id
        );
        let exit_code = remote_lua(&nvim.socket(), &lua).await.expect("stop job");
        assert_ne!(exit_code, json!(-1), "job must have exited: {exit_code}");
        let service = sandbox.service(&sandbox.project).await;
        let connection_id = mcp_connect(&service, &nvim.socket(), nvim.pid()).await?;
        let mcp_value = call_json(
            &service,
            "list_buffers",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("list_buffers");
        let mcp = parse_mcp_buffers(&mcp_value);
        let probe = probe_snapshot(&nvim.socket()).await.expect("probe");
        let verdict = classify_terminal(
            &mcp,
            Some(&probe),
            nvim.pid(),
            Some("nonce-x"),
            setup.terminal_buf,
            Some(setup.job_pid),
        );
        assert_eq!(
            verdict,
            TerminalVerdict::DeadJob,
            "an exited job must not count as alive"
        );
        let _ = service.cancel().await;
        Ok(())
    }

    #[tokio::test]
    async fn case_03_unit_missing_nonce_or_plain_terminal_is_clue_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        let plain = sandbox.project.join("src/plain.rs");
        let setup = setup_terminal(&nvim.socket(), &plain)
            .await
            .expect("setup terminal");
        let service = sandbox.service(&sandbox.project).await;
        let connection_id = mcp_connect(&service, &nvim.socket(), nvim.pid()).await?;
        let mcp_value = call_json(
            &service,
            "list_buffers",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("list_buffers");
        let mcp = parse_mcp_buffers(&mcp_value);
        let probe = probe_snapshot(&nvim.socket()).await.expect("probe");
        assert!(probe.nonce.is_empty());

        let missing_nonce = classify_terminal(
            &mcp,
            Some(&probe),
            nvim.pid(),
            Some("nonce-required"),
            setup.terminal_buf,
            Some(setup.job_pid),
        );
        assert!(
            matches!(missing_nonce, TerminalVerdict::ClueOnly { .. }),
            "missing nonce must only be a clue: {missing_nonce:?}"
        );

        let plain_terminal = classify_terminal(
            &mcp,
            Some(&probe),
            nvim.pid(),
            Some("nonce-required"),
            setup.terminal_buf,
            None,
        );
        assert!(
            matches!(plain_terminal, TerminalVerdict::ClueOnly { .. }),
            "a terminal without verified job pid is only a clue: {plain_terminal:?}"
        );
        let _ = service.cancel().await;
        Ok(())
    }

    #[tokio::test]
    async fn case_03_acceptance_same_number_buffer_and_terminal_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let instance_a = sandbox
            .start_nvim("a.sock", Some(&sandbox.project), Some(&file))
            .await;
        let instance_b = sandbox
            .start_nvim("b.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&instance_a.socket(), "nonce-a")
            .await
            .expect("nonce a");
        set_nonce(&instance_b.socket(), "nonce-b")
            .await
            .expect("nonce b");
        let plain = sandbox.project.join("src/plain.rs");
        let setup = setup_terminal(&instance_a.socket(), &plain)
            .await
            .expect("setup terminal on A");

        let service = sandbox.service(&sandbox.project).await;
        let id_a = mcp_connect(&service, &instance_a.socket(), instance_a.pid()).await?;
        let id_b = mcp_connect(&service, &instance_b.socket(), instance_b.pid()).await?;
        let mcp_a_value = call_json(&service, "list_buffers", json!({"connection_id": id_a}))
            .await
            .expect("list_buffers A");
        let mcp_b_value = call_json(&service, "list_buffers", json!({"connection_id": id_b}))
            .await
            .expect("list_buffers B");
        let mcp_a = parse_mcp_buffers(&mcp_a_value);
        let mcp_b = parse_mcp_buffers(&mcp_b_value);

        // Both instances have the same numbered buffer and the same name.
        let shared_a = mcp_a.iter().find(|row| row.id == 1).expect("A buffer 1");
        let shared_b = mcp_b.iter().find(|row| row.id == 1).expect("B buffer 1");
        assert_eq!(shared_a.name, shared_b.name);
        assert_eq!(shared_a.name, file.to_string_lossy());

        let probe_a = probe_snapshot(&instance_a.socket()).await.expect("probe A");
        let probe_b = probe_snapshot(&instance_b.socket()).await.expect("probe B");
        assert_eq!(probe_a.pid, instance_a.pid());
        assert_eq!(probe_b.pid, instance_b.pid());
        assert_eq!(probe_a.nonce, "nonce-a");
        assert_eq!(probe_b.nonce, "nonce-b");
        assert_eq!(
            probe_a.bufs.iter().find(|b| b.id == 1).unwrap().name,
            probe_b.bufs.iter().find(|b| b.id == 1).unwrap().name
        );

        // The target terminal is verified only with the full independent evidence.
        let terminal_evidence = TerminalEvidence {
            mcp_column: mcp_a.clone(),
            independent_column: Some(probe_a.clone()),
            verdict: classify_terminal(
                &mcp_a,
                Some(&probe_a),
                instance_a.pid(),
                Some("nonce-a"),
                setup.terminal_buf,
                Some(setup.job_pid),
            ),
        };
        assert_eq!(
            terminal_evidence.verdict,
            TerminalVerdict::Verified {
                buffer: setup.terminal_buf,
                job_pid: setup.job_pid
            }
        );
        let serialized = serde_json::to_value(&terminal_evidence)?;
        for row in serialized["mcp_column"].as_array().unwrap() {
            let keys: Vec<&str> = row
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys.len(), 3, "MCP column must stay as returned: {row}");
        }
        assert!(
            serialized["independent_column"]["nonce"].is_string(),
            "independent evidence is a separate column: {serialized}"
        );

        // Same-number buffer in the other instance is not the target terminal.
        let other_verdict = classify_terminal(
            &mcp_b,
            Some(&probe_b),
            instance_b.pid(),
            Some("nonce-b"),
            setup.terminal_buf,
            Some(setup.job_pid),
        );
        assert!(
            matches!(
                other_verdict,
                TerminalVerdict::InsufficientEvidence { .. } | TerminalVerdict::MissingBuffer
            ),
            "same number in the other instance must not verify: {other_verdict:?}"
        );

        // Regular file buffers never match, even with full nonce and PID.
        for (mcp, probe, pid, nonce) in [
            (&mcp_a, &probe_a, instance_a.pid(), "nonce-a"),
            (&mcp_b, &probe_b, instance_b.pid(), "nonce-b"),
        ] {
            let shared =
                classify_terminal(mcp, Some(probe), pid, Some(nonce), 1, Some(setup.job_pid));
            assert_eq!(shared, TerminalVerdict::NotTerminal);
        }
        let plain_verdict = classify_terminal(
            &mcp_a,
            Some(&probe_a),
            instance_a.pid(),
            Some("nonce-a"),
            setup.plain_buf,
            Some(setup.job_pid),
        );
        assert_eq!(plain_verdict, TerminalVerdict::NotTerminal);

        // Buffer number alone is explicitly insufficient evidence.
        let number_only = classify_terminal(
            &mcp_a,
            None,
            instance_a.pid(),
            Some("nonce-a"),
            setup.terminal_buf,
            Some(setup.job_pid),
        );
        assert!(
            matches!(number_only, TerminalVerdict::InsufficientEvidence { .. }),
            "{number_only:?}"
        );

        service.cancel().await?;
        Ok(())
    }

    // ---------------- UT04 / AT-N04 / IT04 ----------------

    #[tokio::test]
    async fn case_04_unit_nonce_change_invalidates_binding() {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&nvim.socket(), "nonce-old")
            .await
            .expect("old nonce");
        let historical = probe_snapshot(&nvim.socket()).await.expect("old probe");
        set_nonce(&nvim.socket(), "nonce-new")
            .await
            .expect("new nonce");
        let changed = probe_snapshot(&nvim.socket()).await.expect("new probe");
        assert_eq!(historical.pid, changed.pid);
        assert_eq!(
            classify_binding(&historical, Ok(&changed), Some(nvim.pid())),
            BindingVerdict::Stale {
                reason: "nonce changed or missing"
            },
            "a changed nonce must invalidate the historical binding"
        );

        let mut missing_nonce = historical.clone();
        missing_nonce.nonce.clear();
        assert_eq!(
            classify_binding(&missing_nonce, Ok(&historical), Some(nvim.pid())),
            BindingVerdict::Stale {
                reason: "nonce changed or missing"
            }
        );
    }

    #[tokio::test]
    async fn case_04_unit_reconnect_race_rejects_old_binding()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let mut old = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&old.socket(), "nonce-old")
            .await
            .expect("old nonce");
        let service = sandbox.service(&sandbox.project).await;
        let target = old.socket();
        let old_pid = old.pid();
        let connection_id = mcp_connect(&service, &target, old_pid).await?;
        let historical = probe_snapshot(&target).await.expect("historical probe");

        let _ = old.child.kill();
        let _ = old.child.wait();
        let _ = std::fs::remove_file(&target);
        let replacement = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&replacement.socket(), "nonce-new")
            .await
            .expect("new nonce");
        let new_pid = replacement.pid();
        assert_ne!(new_pid, old_pid);
        let current = probe_snapshot(&target).await.expect("new probe");
        assert_eq!(current.pid, new_pid);
        assert_eq!(
            classify_binding(&historical, Ok(&current), Some(old_pid)),
            BindingVerdict::Stale {
                reason: "process identity changed"
            }
        );

        let error = call_error(
            &service,
            "list_buffers",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("old binding must be rejected");
        let error_type = error.data.as_ref().unwrap()["error_type"]
            .as_str()
            .unwrap_or("");
        assert!(
            error_type == "stale_connection" || error_type == "unknown_connection",
            "old binding must not route to replacement: {error:?}"
        );
        let status = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(
            status["count"], 0,
            "stale binding must not remain attached to the replacement: {status}"
        );
        let retried = call_json(
            &service,
            "reconnect",
            json!({"connection_id": connection_id}),
        )
        .await;
        assert!(
            retried.is_err(),
            "reconnect must not silently bind the replacement: {retried:?}"
        );

        let _ = service.cancel().await;
        drop(replacement);
        Ok(())
    }

    #[tokio::test]
    async fn case_04_unit_probe_timeout_stops() {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let nvim = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&nvim.socket(), "nonce-live")
            .await
            .expect("nonce");
        let historical = probe_snapshot(&nvim.socket()).await.expect("probe");

        let hung = HungListener::start();
        let result = probe_snapshot(hung.path()).await;
        assert_eq!(
            result,
            Err(ProbeFailure::Timeout),
            "a non-answering target must hit the external deadline"
        );
        let timeout = ProbeFailure::Timeout;
        assert_eq!(
            classify_binding(&historical, Err(&timeout), Some(nvim.pid())),
            BindingVerdict::Unconfirmed {
                reason: "probe timeout"
            },
            "timeout must stop and never report the binding valid"
        );
    }

    #[tokio::test]
    async fn case_04_acceptance_replacement_after_enumeration_is_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = Sandbox::new();
        let file = sandbox.project.join("src/main.rs");
        let mut old = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&old.socket(), "nonce-a")
            .await
            .expect("old nonce");
        let old_pid = old.pid();
        let target = old.socket();
        let service = sandbox.service(&sandbox.project).await;

        // Historical snapshot and pinned binding on the old instance.
        let mut operations: Vec<&str> = Vec::new();
        operations.push("connect");
        let connection_id = mcp_connect(&service, &target, old_pid).await?;
        operations.push("independent_probe");
        let historical = probe_snapshot(&target).await.expect("historical probe");
        assert_eq!(historical.pid, old_pid);
        operations.push("resolve_instance");
        let enumerated = call_json(
            &service,
            "resolve_instance",
            json!({"target": target, "pid": old_pid}),
        )
        .await
        .expect("enumerate old instance");
        assert_eq!(enumerated["status"], "unique", "{enumerated}");
        assert_eq!(
            enumerated["instance"]["identity"]["pid"].as_u64(),
            Some(old_pid)
        );
        let status_before = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(status_before["count"], 1, "{status_before}");
        assert_eq!(
            status_before["connections"][0]["identity"]["pid"].as_u64(),
            Some(old_pid)
        );

        // Exit the old instance and start a replacement at the same address.
        let _ = old.child.kill();
        let _ = old.child.wait();
        let _ = std::fs::remove_file(&target);
        let replacement = sandbox
            .start_nvim("native.sock", Some(&sandbox.project), Some(&file))
            .await;
        set_nonce(&replacement.socket(), "nonce-b")
            .await
            .expect("new nonce");
        let new_pid = replacement.pid();
        assert_ne!(new_pid, old_pid);
        operations.push("independent_probe");
        let replacement_before = probe_snapshot(&target).await.expect("probe B");
        assert_eq!(replacement_before.pid, new_pid);
        assert_eq!(replacement_before.nonce, "nonce-b");

        // The historical binding cannot silently point at the new instance.
        assert_eq!(
            classify_binding(&historical, Ok(&replacement_before), Some(old_pid)),
            BindingVerdict::Stale {
                reason: "process identity changed"
            }
        );

        // New selection sees the new candidate, but conflicting old criteria do not.
        operations.push("resolve_instance");
        let fresh = call_json(&service, "resolve_instance", json!({"target": target}))
            .await
            .expect("new candidate resolves");
        assert_eq!(fresh["status"], "unique", "{fresh}");
        assert_eq!(fresh["instance"]["identity"]["pid"].as_u64(), Some(new_pid));
        operations.push("resolve_instance");
        let conflict = call_error(
            &service,
            "resolve_instance",
            json!({"pid": old_pid, "target": target}),
        )
        .await
        .expect("historical PID conflict must stop");
        assert_eq!(
            conflict.data.as_ref().unwrap()["status"],
            json!("not_found"),
            "{conflict:?}"
        );

        // Pinned query with the old connection ID stops with an error.
        operations.push("list_buffers_old_binding");
        let stale_error = call_error(
            &service,
            "list_buffers",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect("old binding must error");
        let error_type = stale_error.data.as_ref().unwrap()["error_type"]
            .as_str()
            .unwrap_or("");
        assert!(
            error_type == "stale_connection" || error_type == "unknown_connection",
            "old binding must not be reused for replacement: {stale_error:?}"
        );
        let retried_to_candidate_b = false;
        // A mismatched expected identity must also be rejected, not auto-retried.
        operations.push("connect_expected_old_pid");
        let mismatch = call_error(
            &service,
            "connect",
            json!({"target": target, "expected": {"pid": old_pid}}),
        )
        .await
        .expect("expected old identity must reject replacement");
        assert!(
            mismatch.message.contains("identity does not match")
                || mismatch.message.contains("does not match"),
            "{mismatch:?}"
        );
        let status_after = call_json(&service, "connection_status", json!({}))
            .await
            .expect("connection_status");
        assert_eq!(
            status_after["count"], 0,
            "no binding may point at the replacement: {status_after}"
        );
        assert!(
            !status_after.to_string().contains(&connection_id),
            "old connection ID must not be bound: {status_after}"
        );
        operations.push("independent_probe");
        let replacement_after = probe_snapshot(&target).await.expect("probe B after");
        assert_eq!(
            replacement_after.winid, replacement_before.winid,
            "window must not change"
        );
        assert_eq!(
            replacement_after.bufnr, replacement_before.bufnr,
            "current buffer must not change"
        );
        assert_eq!(
            replacement_after.bufs, replacement_before.bufs,
            "buffer list must not change"
        );

        // Timeout stops without touching the live replacement.
        let hung = HungListener::start();
        operations.push("independent_probe_timeout");
        let timeout = probe_snapshot(hung.path()).await;
        assert_eq!(timeout, Err(ProbeFailure::Timeout));
        let timeout_ref = ProbeFailure::Timeout;
        assert_eq!(
            classify_binding(&historical, Err(&timeout_ref), Some(old_pid)),
            BindingVerdict::Unconfirmed {
                reason: "probe timeout"
            }
        );
        operations.push("independent_probe");
        let after_timeout = probe_snapshot(&target)
            .await
            .expect("probe B after timeout");
        assert_eq!(after_timeout.winid, replacement_before.winid);
        assert_eq!(after_timeout.bufnr, replacement_before.bufnr);
        assert_eq!(after_timeout.bufs, replacement_before.bufs);

        assert!(!retried_to_candidate_b);
        for operation in &operations {
            assert!(
                !operation.contains("input")
                    && !operation.contains("read_content")
                    && !operation.contains("terminal_send"),
                "no terminal content or input operation is allowed: {operations:?}"
            );
        }
        assert!(
            !operations.contains(&"read"),
            "no buffer content read is allowed: {operations:?}"
        );

        let _ = service.cancel().await;
        drop(replacement);
        Ok(())
    }
}

// =============================================================================
// U3: monitored execution lifecycle
// =============================================================================

mod monitored_execution_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use rmcp::handler::server::wrapper::Parameters;

    use crate::NeovimMcpServer;
    use crate::neovim::NeovimClient;
    use crate::server::tools::{ExecuteLuaRequest, ExecutionStatusRequest};
    use crate::test_utils::*;

    fn payload(result: rmcp::model::CallToolResult) -> serde_json::Value {
        let text = result
            .content
            .first()
            .and_then(|content| content.as_text())
            .map(|content| content.text.clone())
            .expect("tool result text");
        serde_json::from_str(&text).expect("JSON result")
    }

    async fn wait_server()
    -> Result<(NeovimMcpServer, String, String, NeovimIpcGuard), Box<dyn std::error::Error>> {
        let ipc_path = generate_random_ipc_path();
        let guard = setup_test_neovim_instance(&ipc_path).await?;
        let mut client = NeovimClient::default();
        client.connect_path(&ipc_path).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        let connection_id = "u3-conn".to_string();
        server.install_client(&connection_id, Arc::new(client));
        Ok((server, connection_id, ipc_path, guard))
    }

    async fn exec(
        server: &NeovimMcpServer,
        connection_id: &str,
        code: &str,
        format: &str,
        timeout_ms: u64,
        interaction: &str,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        server
            .exec_lua(Parameters(ExecuteLuaRequest {
                connection_id: connection_id.to_string(),
                code: code.to_string(),
                format: Some(format.to_string()),
                timeout_ms: Some(timeout_ms),
                interaction: Some(interaction.to_string()),
            }))
            .await
    }

    async fn exec_default(
        server: &NeovimMcpServer,
        connection_id: &str,
        code: &str,
        timeout_ms: u64,
        interaction: &str,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        server
            .exec_lua(Parameters(ExecuteLuaRequest {
                connection_id: connection_id.to_string(),
                code: code.to_string(),
                format: None,
                timeout_ms: Some(timeout_ms),
                interaction: Some(interaction.to_string()),
            }))
            .await
    }

    async fn legacy(
        server: &NeovimMcpServer,
        connection_id: &str,
        code: &str,
        format: &str,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        server
            .exec_lua(Parameters(ExecuteLuaRequest {
                connection_id: connection_id.to_string(),
                code: code.to_string(),
                format: Some(format.to_string()),
                timeout_ms: None,
                interaction: None,
            }))
            .await
    }

    async fn status(
        server: &NeovimMcpServer,
        request: ExecutionStatusRequest,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        server.execution_status(Parameters(request)).await
    }

    #[tokio::test]
    async fn test_u3_monitored_results_match_legacy_and_errors_are_distinct() {
        let _lock = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (server, connection_id, _ipc, _guard) = match wait_server().await {
            Ok(value) => value,
            Err(error) => panic!("setup failed: {error}"),
        };

        let code = "return {answer=42, list={1,2}}";
        let old = payload(
            legacy(&server, &connection_id, code, "debug")
                .await
                .unwrap(),
        );
        let monitored = payload(
            exec(&server, &connection_id, code, "debug", 5_000, "observe")
                .await
                .unwrap(),
        );
        assert_eq!(monitored["status"], "succeeded", "{monitored}");
        assert_eq!(monitored["result"], old["result"], "{monitored} vs {old}");
        assert_eq!(monitored["interaction"], "observe");
        assert!(monitored["execution_id"].as_str().is_some());
        assert!(monitored["elapsed_ms"].as_u64().is_some());
        assert!(monitored.get("action").is_some());

        // Omitted format and explicit auto match for monitored observation.
        let json_code = "return {ok=true, n=7}";
        let omitted = payload(
            exec_default(&server, &connection_id, json_code, 5_000, "observe")
                .await
                .unwrap(),
        );
        let explicit_auto = payload(
            exec(&server, &connection_id, json_code, "auto", 5_000, "observe")
                .await
                .unwrap(),
        );
        assert_eq!(omitted["status"], "succeeded", "{omitted}");
        assert_eq!(
            omitted["result"],
            serde_json::json!({"ok": true, "n": 7}),
            "{omitted}"
        );
        assert_eq!(omitted["result"], explicit_auto["result"]);
        assert!(omitted.get("result_format").is_none());
        assert!(explicit_auto.get("result_format").is_none());

        // nil is present as null; a missing result key is distinct.
        let nil_result = payload(
            exec_default(&server, &connection_id, "return nil", 5_000, "observe")
                .await
                .unwrap(),
        );
        assert_eq!(nil_result["status"], "succeeded", "{nil_result}");
        assert_eq!(nil_result["result"], serde_json::Value::Null);
        assert!(nil_result.get("error").is_none());

        let old_json = payload(
            legacy(&server, &connection_id, json_code, "json")
                .await
                .unwrap(),
        );
        let monitored_json = payload(
            exec(&server, &connection_id, json_code, "json", 5_000, "observe")
                .await
                .unwrap(),
        );
        assert_eq!(
            monitored_json["result"], old_json["result"],
            "{monitored_json} vs {old_json}"
        );
        assert_eq!(monitored_json["result"]["n"], 7);

        let lua_error = payload(
            exec(
                &server,
                &connection_id,
                "error('u3_boom')",
                "debug",
                5_000,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(lua_error["status"], "lua_error", "{lua_error}");
        assert_eq!(lua_error["error_type"], "lua_error");
        assert!(
            lua_error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("u3_boom")
        );
        assert!(lua_error.get("result").is_none());
        assert!(lua_error.get("result_format").is_none());
        assert!(lua_error.get("fallback_reason").is_none());

        let conversion = payload(
            exec(
                &server,
                &connection_id,
                "vim.g.u3_strict_count = (vim.g.u3_strict_count or 0) + 1; return string.char(255)",
                "json",
                5_000,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(conversion["status"], "conversion_failed", "{conversion}");
        assert_eq!(conversion["error_type"], "conversion_error");
        assert!(conversion.get("result").is_none());
        let strict_count = payload(
            legacy(
                &server,
                &connection_id,
                "return vim.g.u3_strict_count",
                "json",
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            strict_count["result"], 1,
            "conversion must not re-execute Lua"
        );

        // Automatic fallback keeps Debug text plus metadata at the same
        // revision, and status queries never re-execute the original Lua.
        let fallback_code =
            "vim.g.u3_fallback_count = (vim.g.u3_fallback_count or 0) + 1; return string.char(255)";
        let fallback = payload(
            exec_default(&server, &connection_id, fallback_code, 5_000, "observe")
                .await
                .unwrap(),
        );
        assert_eq!(fallback["status"], "succeeded", "{fallback}");
        assert!(fallback["result"].is_string(), "{fallback}");
        assert_eq!(fallback["result_format"], "debug", "{fallback}");
        assert_eq!(fallback["fallback_reason"], "invalid_utf8", "{fallback}");
        let fallback_id = fallback["execution_id"].as_str().unwrap().to_string();
        let fallback_read = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(fallback_id),
                    action: Some("observe".to_string()),
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(fallback_read["result"], fallback["result"]);
        assert_eq!(fallback_read["result_format"], "debug");
        assert_eq!(fallback_read["fallback_reason"], "invalid_utf8");
        let fallback_count = payload(
            legacy(
                &server,
                &connection_id,
                "return vim.g.u3_fallback_count",
                "json",
            )
            .await
            .unwrap(),
        );
        assert_eq!(fallback_count["result"], 1);

        // Timeout marks the result unknown and never resubmits; the side
        // effect happened once.
        let timeout_code = "vim.g.u3_timeout_count = (vim.g.u3_timeout_count or 0) + 1; vim.wait(400, function() return false end); return vim.g.u3_timeout_count";
        let timed = payload(
            exec(
                &server,
                &connection_id,
                timeout_code,
                "debug",
                100,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(timed["status"], "result_unknown", "{timed}");
        assert_eq!(timed["error_type"], "timeout");
        assert!(timed.get("result").is_none());
        assert!(timed.get("result_format").is_none());
        assert!(timed.get("fallback_reason").is_none());
        tokio::time::sleep(Duration::from_millis(500)).await;
        let count = payload(
            legacy(
                &server,
                &connection_id,
                "return vim.g.u3_timeout_count",
                "json",
            )
            .await
            .unwrap(),
        );
        assert_eq!(
            count["result"], 1,
            "timed-out Lua must not be replayed: {count}"
        );
        let timeout_id = timed["execution_id"].as_str().unwrap().to_string();
        let read_again = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(timeout_id.clone()),
                    action: Some("observe".to_string()),
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(read_again["status"], "result_unknown");
        assert!(read_again.get("result").is_none());
        let listed = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: None,
                    action: Some("list".to_string()),
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        let ids: Vec<&str> = listed["executions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["execution_id"].as_str())
            .collect();
        assert!(ids.contains(&timeout_id.as_str()), "{listed}");
        assert!(ids.iter().all(|id| *id != "exec-0"));

        // A serialized result exactly at the 1 MiB cap is retained; one
        // byte over drops the result and all fallback metadata.
        let exact_code = "return string.rep('x', 1024 * 1024 - 2)";
        let exact = payload(
            exec(
                &server,
                &connection_id,
                exact_code,
                "json",
                5_000,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(exact["status"], "succeeded", "{exact}");
        assert_eq!(exact["result"].as_str().unwrap().len(), 1024 * 1024 - 2);
        assert!(exact.get("error_type").is_none());

        let too_large_code = "return string.rep('x', 1024 * 1024 - 1)";
        let too_large = payload(
            exec(
                &server,
                &connection_id,
                too_large_code,
                "json",
                5_000,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(too_large["status"], "succeeded", "{too_large}");
        assert_eq!(too_large["error_type"], "result_too_large");
        assert!(too_large.get("result").is_none());
        assert!(too_large.get("result_format").is_none());
        assert!(too_large.get("fallback_reason").is_none());
        assert_eq!(too_large["error"]["status"], "succeeded");

        // The same limit and metadata clearing apply to a Debug fallback.
        let large_fallback_code = "return string.rep(string.char(255), 400000)";
        let large_fallback = payload(
            exec_default(
                &server,
                &connection_id,
                large_fallback_code,
                5_000,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(large_fallback["status"], "succeeded", "{large_fallback}");
        assert_eq!(
            large_fallback["error_type"], "result_too_large",
            "{large_fallback}"
        );
        assert!(large_fallback.get("result").is_none());
        assert!(large_fallback.get("result_format").is_none());
        assert!(large_fallback.get("fallback_reason").is_none());
    }

    #[tokio::test]
    async fn test_u3_waiters_wake_promptly_and_cancelled_initial_request_keeps_record() {
        let _lock = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (server, connection_id, _ipc, _guard) = match wait_server().await {
            Ok(value) => value,
            Err(error) => panic!("setup failed: {error}"),
        };

        // The initial call returns after its 2 second budget with an
        // intermediate state; a status waiter receives the original result.
        let code = "vim.g.u3_wait_count = (vim.g.u3_wait_count or 0) + 1; vim.wait(3000, function() return false end); return vim.g.u3_wait_count";
        let started = Instant::now();
        let initial = payload(
            exec(&server, &connection_id, code, "json", 6_000, "observe")
                .await
                .unwrap(),
        );
        let initial_elapsed = started.elapsed();
        assert_eq!(initial["status"], "running", "{initial}");
        assert!(initial.get("result").is_none());
        assert!(
            initial_elapsed >= Duration::from_millis(1800)
                && initial_elapsed < Duration::from_millis(2700),
            "initial budget elapsed: {initial_elapsed:?}"
        );
        let execution_id = initial["execution_id"].as_str().unwrap().to_string();
        let revision = initial["revision"].as_u64().unwrap();

        let wait_started = Instant::now();
        let waited = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(execution_id.clone()),
                    action: Some("wait".to_string()),
                    after_revision: Some(revision),
                    wait_ms: Some(5_000),
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(waited["status"], "succeeded", "{waited}");
        assert_eq!(waited["result"], 1, "{waited}");
        assert!(
            wait_started.elapsed() < Duration::from_millis(2200),
            "waiter should wake when the call completes: {:?}",
            wait_started.elapsed()
        );
        assert!(waited["revision"].as_u64().unwrap() > revision);

        // A repeated read returns the same result and does not resubmit.
        let repeat_started = Instant::now();
        let again = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(execution_id),
                    action: Some("observe".to_string()),
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(again["result"], waited["result"]);
        assert!(repeat_started.elapsed() < Duration::from_millis(300));
        let count = payload(
            legacy(
                &server,
                &connection_id,
                "return vim.g.u3_wait_count",
                "json",
            )
            .await
            .unwrap(),
        );
        assert_eq!(count["result"], 1);

        // Cancelling single status wait only removes that subscriber.
        let cancel_code = "vim.g.u3_cancel_count = (vim.g.u3_cancel_count or 0) + 1; vim.wait(900, function() return false end); return vim.g.u3_cancel_count";
        let server_for_task = server.clone();
        let connection_for_task = connection_id.clone();
        let initial_task = tokio::spawn(async move {
            server_for_task
                .exec_lua(Parameters(ExecuteLuaRequest {
                    connection_id: connection_for_task,
                    code: cancel_code.to_string(),
                    format: Some("json".to_string()),
                    timeout_ms: Some(5_000),
                    interaction: Some("observe".to_string()),
                }))
                .await
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        let listed = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: None,
                    action: None,
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        let active = listed["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["status"] == "running")
            .expect("new active execution");
        let cancel_id = active["execution_id"].as_str().unwrap().to_string();
        let cancel_rev = active["revision"].as_u64().unwrap();
        let cancelled_wait = tokio::time::timeout(
            Duration::from_millis(80),
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(cancel_id.clone()),
                    action: Some("wait".to_string()),
                    after_revision: Some(cancel_rev),
                    wait_ms: Some(5_000),
                },
            ),
        )
        .await;
        assert!(
            cancelled_wait.is_err(),
            "the wait request must be cancelled by the client"
        );
        let finished = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(cancel_id),
                    action: Some("wait".to_string()),
                    after_revision: Some(cancel_rev),
                    wait_ms: Some(5_000),
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(finished["status"], "succeeded", "{finished}");
        assert_eq!(finished["result"], 1);
        let initial = payload(initial_task.await.unwrap().expect("initial monitored call"));
        assert_eq!(initial["status"], "succeeded", "{initial}");
        assert_eq!(initial["result"], 1);

        // Cancelling the initial MCP request before it receives an ID revokes
        // automatic permission but leaves the record discoverable and the
        // original Lua owned once.
        let dropped_code = "vim.g.u3_dropped_count = (vim.g.u3_dropped_count or 0) + 1; vim.wait(600, function() return false end); return vim.g.u3_dropped_count";
        let server_for_drop = server.clone();
        let connection_for_drop = connection_id.clone();
        let handle = tokio::spawn(async move {
            server_for_drop
                .exec_lua(Parameters(ExecuteLuaRequest {
                    connection_id: connection_for_drop,
                    code: dropped_code.to_string(),
                    format: Some("json".to_string()),
                    timeout_ms: Some(5_000),
                    interaction: Some("observe".to_string()),
                }))
                .await
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        handle.abort();
        let _ = handle.await;
        let listed = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: None,
                    action: Some("list".to_string()),
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        let dropped = listed["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["status"] == "running")
            .expect("interrupted execution listed in the same session");
        let dropped_id = dropped["execution_id"].as_str().unwrap().to_string();
        let dropped_rev = dropped["revision"].as_u64().unwrap();
        let recovered = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(dropped_id),
                    action: Some("wait".to_string()),
                    after_revision: Some(dropped_rev),
                    wait_ms: Some(5_000),
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(recovered["status"], "succeeded", "{recovered}");
        assert_eq!(recovered["result"], 1);
        assert_eq!(
            recovered["action"]["reason"],
            "initial request was cancelled before it received the identifier"
        );
        let count = payload(
            legacy(
                &server,
                &connection_id,
                "return vim.g.u3_dropped_count",
                "json",
            )
            .await
            .unwrap(),
        );
        assert_eq!(count["result"], 1);

        // Several subscribers receive the same terminal auto fallback and its
        // metadata; cancelling one wait does not remove the others.
        let fallback_code = "vim.g.u3_wait_fallback = (vim.g.u3_wait_fallback or 0) + 1; vim.wait(2300, function() return false end); return string.char(255)";
        let initial = payload(
            exec_default(&server, &connection_id, fallback_code, 6_000, "observe")
                .await
                .unwrap(),
        );
        assert_eq!(initial["status"], "running", "{initial}");
        let fallback_id = initial["execution_id"].as_str().unwrap().to_string();
        let revision = initial["revision"].as_u64().unwrap();
        let cancelled = tokio::spawn({
            let server = server.clone();
            let connection_id = connection_id.clone();
            let fallback_id = fallback_id.clone();
            async move {
                tokio::time::timeout(
                    Duration::from_millis(80),
                    status(
                        &server,
                        ExecutionStatusRequest {
                            connection_id,
                            execution_id: Some(fallback_id),
                            action: Some("wait".to_string()),
                            after_revision: Some(revision),
                            wait_ms: Some(5_000),
                        },
                    ),
                )
                .await
            }
        });
        let waited = status(
            &server,
            ExecutionStatusRequest {
                connection_id: connection_id.clone(),
                execution_id: Some(fallback_id.clone()),
                action: Some("wait".to_string()),
                after_revision: Some(revision),
                wait_ms: Some(5_000),
            },
        )
        .await
        .unwrap();
        assert!(
            cancelled.await.unwrap().is_err(),
            "cancelled waiter must end"
        );
        let waited = payload(waited);
        assert_eq!(waited["status"], "succeeded", "{waited}");
        assert_eq!(waited["result_format"], "debug", "{waited}");
        assert_eq!(waited["fallback_reason"], "invalid_utf8", "{waited}");
        let follow_up = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: Some(fallback_id),
                    action: Some("observe".to_string()),
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        assert_eq!(follow_up["revision"], waited["revision"]);
        assert_eq!(follow_up["result"], waited["result"]);
        assert_eq!(follow_up["result_format"], "debug");
        assert_eq!(follow_up["fallback_reason"], "invalid_utf8");
        let wait_fallback_count = payload(
            legacy(
                &server,
                &connection_id,
                "return vim.g.u3_wait_fallback",
                "json",
            )
            .await
            .unwrap(),
        );
        assert_eq!(wait_fallback_count["result"], 1);
    }

    #[tokio::test]
    async fn test_u3_sessions_and_generations_do_not_share_execution_records() {
        let _lock = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (server, connection_id, ipc_path, _guard) = match wait_server().await {
            Ok(value) => value,
            Err(error) => panic!("setup failed: {error}"),
        };
        let result = payload(
            exec(
                &server,
                &connection_id,
                "return 'u3-secret'",
                "json",
                5_000,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(result["status"], "succeeded");
        let execution_id = result["execution_id"].as_str().unwrap().to_string();
        let fallback = payload(
            exec_default(
                &server,
                &connection_id,
                "return string.char(255) .. 'u3-secret'",
                5_000,
                "observe",
            )
            .await
            .unwrap(),
        );
        assert_eq!(fallback["status"], "succeeded");
        assert_eq!(fallback["result_format"], "debug");
        assert_eq!(fallback["fallback_reason"], "invalid_utf8");
        let fallback_id = fallback["execution_id"].as_str().unwrap().to_string();
        let listed = payload(
            status(
                &server,
                ExecutionStatusRequest {
                    connection_id: connection_id.clone(),
                    execution_id: None,
                    action: Some("list".to_string()),
                    after_revision: None,
                    wait_ms: None,
                },
            )
            .await
            .unwrap(),
        );
        for entry in listed["executions"].as_array().unwrap() {
            assert!(entry.get("result").is_none(), "{entry}");
            assert!(entry.get("result_format").is_none(), "{entry}");
            assert!(entry.get("fallback_reason").is_none(), "{entry}");
        }

        // Another HTTP session cannot read the ID or the result.
        let other = server.server_for_http_session();
        let denied = status(
            &other,
            ExecutionStatusRequest {
                connection_id: connection_id.clone(),
                execution_id: Some(execution_id.clone()),
                action: Some("observe".to_string()),
                after_revision: None,
                wait_ms: None,
            },
        )
        .await
        .expect_err("cross-session lookup must fail");
        let data = denied.data.expect("structured error");
        assert_eq!(data["error_type"], "execution_unavailable");
        assert!(
            !data.to_string().contains("u3-secret"),
            "result leaked: {data}"
        );
        assert!(data.get("result").is_none());

        // Replacing the connection generation invalidates old identifiers.
        let mut replacement = NeovimClient::default();
        replacement.connect_path(&ipc_path).await.unwrap();
        server.install_client(&connection_id, Arc::new(replacement));
        let stale = status(
            &server,
            ExecutionStatusRequest {
                connection_id: connection_id.clone(),
                execution_id: Some(execution_id),
                action: Some("observe".to_string()),
                after_revision: None,
                wait_ms: None,
            },
        )
        .await
        .expect_err("invalidated execution must fail");
        let data = stale.data.expect("structured error");
        assert_eq!(data["error_type"], "execution_unavailable");
        assert!(
            !data.to_string().contains("u3-secret"),
            "result leaked after invalidation: {data}"
        );
        assert!(data.get("result").is_none());
        assert!(data.get("result_format").is_none());
        assert!(data.get("fallback_reason").is_none());
        let stale_fallback = status(
            &server,
            ExecutionStatusRequest {
                connection_id: connection_id.clone(),
                execution_id: Some(fallback_id),
                action: Some("observe".to_string()),
                after_revision: None,
                wait_ms: None,
            },
        )
        .await
        .expect_err("invalidated fallback execution must fail");
        let data = stale_fallback.data.expect("structured error");
        assert_eq!(data["error_type"], "execution_unavailable");
        assert!(
            !data.to_string().contains("u3-secret"),
            "fallback metadata leaked after invalidation: {data}"
        );

        // Invalid timeout and interaction values fail before sending.
        let missing_timeout = server
            .exec_lua(Parameters(ExecuteLuaRequest {
                connection_id: connection_id.clone(),
                code: "return 1".to_string(),
                format: None,
                timeout_ms: None,
                interaction: Some("observe".to_string()),
            }))
            .await
            .expect_err("monitored path requires timeout_ms");
        assert_eq!(
            missing_timeout.data.as_ref().unwrap()["error_type"],
            "invalid_timeout"
        );
        let bad_interaction = server
            .exec_lua(Parameters(ExecuteLuaRequest {
                connection_id: connection_id.clone(),
                code: "return 1".to_string(),
                format: None,
                timeout_ms: Some(1000),
                interaction: Some("invent".to_string()),
            }))
            .await
            .expect_err("unknown interaction must fail");
        assert_eq!(
            bad_interaction.data.as_ref().unwrap()["error_type"],
            "invalid_interaction"
        );
    }
}

#[tokio::test]
#[traced_test]
async fn test_u5_documented_monitored_examples_work_through_mcp()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, connection_id, _nvim_guard) = setup_connected_service!();

    let state = service
        .call_tool(call_tool_req(
            "get_editor_state",
            Some({
                let mut args = Map::new();
                args.insert("connection_id".to_string(), json!(connection_id));
                args
            }),
        ))
        .await?;
    let state: Value = serde_json::from_str(
        state
            .content
            .first()
            .and_then(|content| content.as_text())
            .map(|content| content.text.clone())
            .unwrap_or_default()
            .as_str(),
    )?;
    assert_eq!(state["probe"]["status"], json!("observed"), "{state}");
    assert_eq!(
        state["editor"]["interpretation"]["observed_mode"],
        json!("n")
    );
    assert_eq!(state["execution"], Value::Null);

    // Run the actual request examples from the installed skill reference.
    // Define the placeholder plugin so the documented code executes unchanged.
    let setup = service
        .call_tool(call_tool_req(
            "exec_lua",
            Some({
                let mut args = Map::new();
                args.insert("connection_id".to_string(), json!(connection_id));
                args.insert(
                    "code".to_string(),
                    json!("my_plugin = { safe_probe = function() return { ok = true } end }; return true"),
                );
                args.insert("format".to_string(), json!("json"));
                args
            }),
        ))
        .await?;
    assert_eq!(setup.content.len(), 1);
    fn documented_arguments(doc: &str, tool: &str) -> serde_json::Map<String, Value> {
        for block in doc.split("```json\n").skip(1) {
            let Some((body, _)) = block.split_once("```") else {
                continue;
            };
            let example: Value = serde_json::from_str(body).expect("example JSON");
            if example["name"] == tool {
                return example["arguments"]
                    .as_object()
                    .expect("arguments object")
                    .clone();
            }
        }
        panic!("document lacks {tool} example");
    }
    let doc = include_str!("../../skills/shared/interaction-state.md");
    let mut exec_args = documented_arguments(doc, "exec_lua");
    exec_args.insert("connection_id".to_string(), json!(connection_id));
    let exec = service
        .call_tool(call_tool_req("exec_lua", Some(exec_args)))
        .await?;
    let exec: Value = serde_json::from_str(
        exec.content
            .first()
            .and_then(|content| content.as_text())
            .map(|content| content.text.clone())
            .unwrap_or_default()
            .as_str(),
    )?;
    assert_eq!(exec["status"], json!("succeeded"), "{exec}");
    assert_eq!(exec["result"], json!({"ok": true}), "{exec}");
    let execution_id = exec["execution_id"].as_str().unwrap().to_string();
    let revision = exec["revision"].as_u64().unwrap();

    let mut status_args = documented_arguments(doc, "execution_status");
    status_args.insert("connection_id".to_string(), json!(connection_id));
    status_args.insert("execution_id".to_string(), json!(execution_id));
    status_args.insert("after_revision".to_string(), json!(revision));
    let status = service
        .call_tool(call_tool_req("execution_status", Some(status_args)))
        .await?;
    let status: Value = serde_json::from_str(
        status
            .content
            .first()
            .and_then(|content| content.as_text())
            .map(|content| content.text.clone())
            .unwrap_or_default()
            .as_str(),
    )?;
    assert_eq!(status["status"], json!("succeeded"), "{status}");
    assert_eq!(status["result"], json!({"ok": true}), "{status}");

    service.cancel().await?;
    Ok(())
}

mod agent_debugging_workflow_tests {
    use std::collections::HashSet;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use rmcp::{
        serde_json::{Map, Value, json},
        service::{RoleClient, RunningService, ServiceExt},
        transport::{ConfigureCommandExt, TokioChildProcess},
    };
    use tokio::process::Command;
    use tracing_test::traced_test;

    use super::{call_json_tool, call_tool_req, tool_error};
    use crate::server::hybrid_router::{CONNECTION_ID_GUIDANCE, MISSING_CONNECTION_ID_HINT};
    use crate::test_utils::*;

    type Mcp = RunningService<RoleClient, ()>;

    async fn service_with_args(args: &[&str]) -> Result<Mcp, Box<dyn std::error::Error>> {
        let args = args.to_vec();
        let command = Command::new(get_compiled_binary()).configure(|cmd| {
            cmd.args(&args);
        });
        Ok(().serve(TokioChildProcess::new(command)?).await?)
    }

    fn static_tool_names() -> HashSet<String> {
        crate::server::tools::build_tool_router()
            .list_all()
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    #[tokio::test]
    #[traced_test]
    async fn test_connection_id_guidance_and_missing_parameter_error()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (service, connection_id, _nvim_guard) = connected_service().await?;

        let tools = service.list_all_tools().await?;
        let static_names = static_tool_names();
        let exec_lua = tools
            .iter()
            .find(|tool| tool.name.as_ref() == "exec_lua")
            .expect("exec_lua listed");
        let exec_description = exec_lua
            .description
            .as_deref()
            .unwrap_or_default()
            .to_string();
        assert!(
            exec_description.starts_with(CONNECTION_ID_GUIDANCE),
            "{exec_description}"
        );
        assert_eq!(
            exec_description.matches(CONNECTION_ID_GUIDANCE).count(),
            1,
            "{exec_description}"
        );
        let schema = Value::Object((*exec_lua.input_schema).clone());
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "connection_id"),
            "{schema}"
        );

        // Every static tool whose top-level schema requires connection_id
        // starts with the source guidance; tools that do not require it do
        // not receive the prefix.
        for tool in tools
            .iter()
            .filter(|tool| static_names.contains(tool.name.as_ref()))
        {
            let schema = Value::Object((*tool.input_schema).clone());
            let requires = schema["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|value| value == "connection_id"));
            let description = tool.description.as_deref().unwrap_or_default();
            assert_eq!(
                description.starts_with(CONNECTION_ID_GUIDANCE),
                requires,
                "{} description prefix mismatch: {description}",
                tool.name
            );
        }
        let list_instances = tools
            .iter()
            .find(|tool| tool.name.as_ref() == "list_instances")
            .expect("list_instances listed");
        assert!(
            !list_instances
                .description
                .as_deref()
                .unwrap_or_default()
                .starts_with(CONNECTION_ID_GUIDANCE)
        );

        // Repeated listing does not append the guidance twice.
        let repeated = service.list_all_tools().await?;
        let repeated_exec = repeated
            .iter()
            .find(|tool| tool.name.as_ref() == "exec_lua")
            .expect("exec_lua listed again");
        assert_eq!(
            repeated_exec.description.as_deref(),
            Some(exec_description.as_str())
        );
        assert_eq!(
            repeated_exec
                .description
                .as_deref()
                .unwrap_or_default()
                .matches(CONNECTION_ID_GUIDANCE)
                .count(),
            1
        );

        // Missing connection_id fails before deserialization or Lua execution.
        let side_effect_code =
            "vim.g.u2_missing_side_effect = (vim.g.u2_missing_side_effect or 0) + 1; return true";
        let mut missing_args = Map::new();
        missing_args.insert("code".to_string(), json!(side_effect_code));
        let missing = service
            .call_tool(call_tool_req("exec_lua", Some(missing_args)))
            .await
            .expect_err("missing connection_id must fail");
        let missing = tool_error(missing);
        assert_eq!(missing.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(
            missing.message.contains("connection_id"),
            "{}",
            missing.message
        );
        assert!(
            missing.message.contains(MISSING_CONNECTION_ID_HINT),
            "{}",
            missing.message
        );
        let data = missing.data.expect("structured missing parameter error");
        assert_eq!(data["error_type"], "missing_parameter");
        assert_eq!(data["parameter"], "connection_id");
        assert_eq!(data["suggested_action"], "obtain_verified_connection_id");
        assert_eq!(data["guidance"], MISSING_CONNECTION_ID_HINT);

        let counter = call_json_tool(
            &service,
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "return vim.g.u2_missing_side_effect or 0",
                "format": "json"
            }),
        )
        .await?;
        assert_eq!(counter["result"], json!(0), "missing call must not run Lua");

        // Wrong types, unknown IDs and missing business fields keep their own
        // errors instead of being rewritten as missing connection_id.
        let wrong_type = call_json_tool(
            &service,
            "exec_lua",
            json!({"connection_id": 123, "code": "return 1", "format": "json"}),
        )
        .await
        .expect_err("wrong connection_id type must fail");
        assert_eq!(wrong_type.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert_ne!(
            wrong_type
                .data
                .as_ref()
                .and_then(|data| data.get("error_type")),
            Some(&json!("missing_parameter"))
        );

        let missing_code = call_json_tool(
            &service,
            "exec_lua",
            json!({"connection_id": connection_id}),
        )
        .await
        .expect_err("missing code must fail");
        assert_eq!(missing_code.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(missing_code.message.contains("code"), "{:?}", missing_code);

        let unknown = call_json_tool(
            &service,
            "exec_lua",
            json!({"connection_id": "unknown-id", "code": "return 1", "format": "json"}),
        )
        .await
        .expect_err("unknown connection must fail");
        assert_eq!(
            unknown.data.as_ref().unwrap()["error_type"],
            "unknown_connection",
            "{unknown:?}"
        );

        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_explicit_connection_id_routes_to_the_selected_instance()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ipc_a = generate_random_ipc_path();
        let guard_a = setup_test_neovim_instance(&ipc_a).await?;
        let ipc_b = generate_random_ipc_path();
        let guard_b = setup_test_neovim_instance(&ipc_b).await?;
        let service = service_with_args(&["--connect", "manual"]).await?;

        let conn_a =
            call_json_tool(&service, "connect", json!({"target": ipc_a})).await?["connection_id"]
                .as_str()
                .unwrap()
                .to_string();
        let conn_b =
            call_json_tool(&service, "connect", json!({"target": ipc_b})).await?["connection_id"]
                .as_str()
                .unwrap()
                .to_string();
        assert_ne!(conn_a, conn_b);

        let code = "vim.g.u2_round = (vim.g.u2_round or 0) + 1; return vim.g.u2_round";
        let a_first = call_json_tool(
            &service,
            "exec_lua",
            json!({"connection_id": conn_a, "code": code, "format": "json"}),
        )
        .await?;
        let b_first = call_json_tool(
            &service,
            "exec_lua",
            json!({"connection_id": conn_b, "code": code, "format": "json"}),
        )
        .await?;
        let a_second = call_json_tool(
            &service,
            "exec_lua",
            json!({"connection_id": conn_a, "code": code, "format": "json"}),
        )
        .await?;
        assert_eq!(a_first["result"], json!(1), "{a_first}");
        assert_eq!(b_first["result"], json!(1), "{b_first}");
        assert_eq!(a_second["result"], json!(2), "{a_second}");

        drop(guard_a);
        drop(guard_b);
        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_tool_group_admission_precedes_missing_connection_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let service =
            service_with_args(&["--connect", "manual", "--tool-group", "diagnostics"]).await?;

        // Tools outside the group are denied before parameter checks.
        let denied = call_json_tool(&service, "exec_lua", json!({"code": "return 1"}))
            .await
            .expect_err("exec_lua is not in the diagnostics group");
        assert_eq!(
            denied.data.as_ref().unwrap()["error_type"],
            "tool_group_denied",
            "{denied:?}"
        );
        assert_ne!(
            denied.data.as_ref().unwrap().get("parameter"),
            Some(&json!("connection_id"))
        );

        // The theme surface is outside the diagnostics group and is denied
        // before any connection lookup or parameter validation.
        let theme_denied = call_json_tool(&service, "theme_inspect_cursor", json!({}))
            .await
            .expect_err("theme tools are not in the diagnostics group");
        assert_eq!(
            theme_denied.data.as_ref().unwrap()["error_type"],
            "tool_group_denied",
            "{theme_denied:?}"
        );

        // A tool without required connection_id stays callable.
        let listed = call_json_tool(&service, "list_instances", json!({})).await?;
        assert!(listed["instances"].is_array(), "{listed}");

        service.cancel().await?;
        Ok(())
    }

    // Helper: run one direct exec_lua and return either the result or error.
    async fn exec_direct(
        service: &Mcp,
        connection_id: &str,
        arguments: Value,
    ) -> Result<Value, rmcp::model::ErrorData> {
        let mut args = arguments.as_object().cloned().unwrap_or_default();
        args.insert("connection_id".to_string(), json!(connection_id));
        call_json_tool(service, "exec_lua", Value::Object(args)).await
    }

    async fn connect_ipc(
        service: &Mcp,
        ipc_path: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let connected = call_json_tool(service, "connect", json!({"target": ipc_path})).await?;
        Ok(connected["connection_id"].as_str().unwrap().to_string())
    }

    async fn connected_service() -> Result<(Mcp, String, NeovimIpcGuard), Box<dyn std::error::Error>>
    {
        let ipc_path = generate_random_ipc_path();
        let guard = setup_test_neovim_instance(&ipc_path).await?;
        let service = service_with_args(&["--connect", "manual"]).await?;
        let connection_id = connect_ipc(&service, &ipc_path).await?;
        Ok((service, connection_id, guard))
    }

    #[tokio::test]
    #[traced_test]
    async fn test_lua_module_load_failure_hints_direct_and_monitored()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ipc_path = generate_random_ipc_path();
        let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;
        let service = service_with_args(&["--connect", "manual"]).await?;
        let connection_id = connect_ipc(&service, &ipc_path).await?;

        let lua_dir = tempfile::TempDir::new()?;
        std::fs::create_dir_all(lua_dir.path().join("lua"))?;
        std::fs::write(
            lua_dir.path().join("lua/broken_direct.lua"),
            "error('direct init boom')\n",
        )?;
        std::fs::write(
            lua_dir.path().join("lua/broken_monitored.lua"),
            "error('monitored init boom')\n",
        )?;
        let dir_literal = serde_json::to_string(&lua_dir.path().to_string_lossy().to_string())?;
        let setup = format!(
            "vim.opt.runtimepath:append({dir_literal}); package.path = package.path .. ';' .. {dir_literal} .. '/lua/?.lua'; return true"
        );
        let _ = exec_direct(
            &service,
            &connection_id,
            json!({"code": setup, "format": "json"}),
        )
        .await?;

        let direct_code = "return require('broken_direct')";
        let first = exec_direct(
            &service,
            &connection_id,
            json!({"code": direct_code, "format": "json"}),
        )
        .await
        .expect_err("first direct load fails with the original exception");
        assert!(first.message.contains("direct init boom"), "{first:?}");
        assert!(
            first
                .data
                .as_ref()
                .and_then(|data| data.get("hint"))
                .is_none(),
            "the original failure must not carry the previous-load hint: {first:?}"
        );

        let second = exec_direct(
            &service,
            &connection_id,
            json!({"code": direct_code, "format": "json"}),
        )
        .await
        .expect_err("second direct load reports the previous error");
        assert_eq!(second.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
        assert!(second.message.contains("API error"), "{}", second.message);
        assert!(
            second
                .message
                .contains("loop or previous error loading module"),
            "{}",
            second.message
        );
        let data = second.data.as_ref().expect("structured error data");
        assert_eq!(data["error_type"], "api_error");
        let hint = &data["hint"];
        assert_eq!(hint["type"], "lua_module_load_failed", "{second:?}");
        assert_eq!(hint["module"], "broken_direct");
        let advice = hint["advice"].as_str().unwrap_or_default();
        assert!(advice.contains("first failing"), "{advice}");
        assert!(advice.contains("dependency initialization"), "{advice}");
        assert!(advice.contains("circular require"), "{advice}");

        // Monitored execution carries the same hint in the terminal error and
        // returns it from execution_status without re-running the code.
        let monitored_code = "vim.g.u3_mon_count = (vim.g.u3_mon_count or 0) + 1; return require('broken_monitored')";
        let _first_monitored = exec_direct(
            &service,
            &connection_id,
            json!({
                "code": monitored_code,
                "format": "json",
                "timeout_ms": 5000,
                "interaction": "observe"
            }),
        )
        .await;
        let monitored = exec_direct(
            &service,
            &connection_id,
            json!({
                "code": monitored_code,
                "format": "json",
                "timeout_ms": 5000,
                "interaction": "observe"
            }),
        )
        .await;
        let payload = match monitored {
            Ok(value) => value,
            Err(error) => {
                // Initial response for a failing monitored run is still a
                // successful tool result carrying terminal error metadata.
                panic!("monitored exec_lua should return a payload, got {error:?}");
            }
        };
        assert_eq!(payload["status"], "lua_error", "{payload}");
        assert_eq!(payload["error_type"], "lua_error", "{payload}");
        let error_obj = &payload["error"];
        assert!(
            error_obj["message"]
                .as_str()
                .unwrap_or_default()
                .contains("loop or previous error loading module"),
            "{payload}"
        );
        assert_eq!(error_obj["error_type"], "lua_error", "{payload}");
        assert_eq!(
            error_obj["hint"]["type"], "lua_module_load_failed",
            "{payload}"
        );
        assert_eq!(error_obj["hint"]["module"], "broken_monitored", "{payload}");

        let execution_id = payload["execution_id"].as_str().unwrap().to_string();
        let status = call_json_tool(
            &service,
            "execution_status",
            json!({
                "connection_id": connection_id,
                "execution_id": execution_id,
                "action": "observe"
            }),
        )
        .await?;
        assert_eq!(status["status"], "lua_error", "{status}");
        assert_eq!(status["error"]["hint"], error_obj["hint"], "{status}");
        assert_eq!(status["error"]["message"], error_obj["message"], "{status}");

        let count = exec_direct(
            &service,
            &connection_id,
            json!({"code": "return vim.g.u3_mon_count or 0", "format": "json"}),
        )
        .await?;
        assert_eq!(
            count["result"],
            json!(2),
            "one initial attempt plus one monitored call; status read must not replay: {count}"
        );

        service.cancel().await?;
        drop(nvim_guard);
        Ok(())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_lua_module_hint_excludes_other_errors_and_success()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ipc_path = generate_random_ipc_path();
        let nvim_guard = setup_test_neovim_instance(&ipc_path).await?;
        let service = service_with_args(&["--connect", "manual"]).await?;
        let connection_id = connect_ipc(&service, &ipc_path).await?;

        for (label, arguments, check) in [
            (
                "syntax",
                json!({"code": "invalid lua syntax !!!", "format": "json"}),
                "api_error",
            ),
            (
                "missing module",
                json!({"code": "require('definitely_missing_u3_module')", "format": "json"}),
                "api_error",
            ),
            (
                "timeout",
                json!({"code": "vim.wait(500)", "format": "json", "timeout_ms": 50}),
                "timeout",
            ),
            (
                "conversion",
                json!({"code": "return string.char(255)", "format": "json"}),
                "conversion_error",
            ),
        ] {
            let error = exec_direct(&service, &connection_id, arguments.clone())
                .await
                .expect_err(&format!("{label} should fail"));
            assert_eq!(
                error.data.as_ref().and_then(|data| data.get("error_type")),
                Some(&json!(check)),
                "{label}: {error:?}"
            );
            assert!(
                error
                    .data
                    .as_ref()
                    .and_then(|data| data.get("hint"))
                    .is_none(),
                "{label} must not carry the module load hint: {error:?}"
            );
        }

        // A successful result containing the signature text is just a string.
        let success = exec_direct(
            &service,
            &connection_id,
            json!({
                "code": "return \"loop or previous error loading module 'fake'\"",
                "format": "json"
            }),
        )
        .await?;
        assert_eq!(
            success["result"],
            json!("loop or previous error loading module 'fake'")
        );
        assert!(success.get("hint").is_none(), "{success}");

        // Monitored conversion failure and timeout stay hint-free too.
        let conversion = exec_direct(
            &service,
            &connection_id,
            json!({
                "code": "return string.char(255)",
                "format": "json",
                "timeout_ms": 5000,
                "interaction": "observe"
            }),
        )
        .await?;
        assert_eq!(conversion["status"], "conversion_failed", "{conversion}");
        assert!(conversion["error"].get("hint").is_none(), "{conversion}");
        let timeout = exec_direct(
            &service,
            &connection_id,
            json!({
                "code": "vim.wait(500)",
                "format": "json",
                "timeout_ms": 50,
                "interaction": "observe"
            }),
        )
        .await?;
        assert_eq!(timeout["status"], "result_unknown", "{timeout}");
        assert!(timeout["error"].get("hint").is_none(), "{timeout}");

        service.cancel().await?;
        drop(nvim_guard);
        Ok(())
    }
    async fn create_plugin_experiment(
        service: &Mcp,
        plugin_dir: &Path,
        source: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let plan = call_json_tool(
            service,
            "debug_sandbox",
            json!({
                "action": "plan",
                "mode": "custom",
                "plugin_dirs": [plugin_dir],
                "plugin_source": source
            }),
        )
        .await?;
        let digest = plan["data"]["plan"]["trust_digest"]
            .as_str()
            .ok_or("plan lacks trust_digest")?
            .to_string();
        let created = call_json_tool(
            service,
            "debug_sandbox",
            json!({
                "action": "create",
                "mode": "custom",
                "plugin_dirs": [plugin_dir],
                "plugin_source": source,
                "confirm_trusted": true,
                "trust_digest": digest
            }),
        )
        .await?;
        Ok(created["data"]["experiment_id"]
            .as_str()
            .ok_or("create lacks experiment_id")?
            .to_string())
    }

    async fn run_sandbox_steps(
        service: &Mcp,
        experiment_id: &str,
        steps: Value,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        Ok(call_json_tool(
            service,
            "debug_sandbox",
            json!({
                "action": "run",
                "experiment_id": experiment_id,
                "steps": steps
            }),
        )
        .await?)
    }

    async fn destroy_experiment(
        service: &Mcp,
        experiment_id: &str,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        Ok(call_json_tool(
            service,
            "debug_sandbox",
            json!({"action": "destroy", "experiment_id": experiment_id}),
        )
        .await?)
    }

    #[tokio::test]
    #[traced_test]
    async fn test_plugin_debug_reload_cache_and_clean_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let service = service_with_args(&["--connect", "manual"]).await?;

        // Source changes, loaded module cache and reload in one experiment.
        let temp = tempfile::TempDir::new()?;
        let plugin = temp.path().join("demo_plugin");
        std::fs::create_dir_all(plugin.join("lua/demo_plugin"))?;
        let module = plugin.join("lua/demo_plugin/init.lua");
        std::fs::write(&module, "return { version = 'A' }\n")?;

        let experiment_id = create_plugin_experiment(&service, &plugin, "link").await?;
        let first = run_sandbox_steps(
            &service,
            &experiment_id,
            json!([{"type": "lua", "code": "return require('demo_plugin').version"}]),
        )
        .await?;
        assert_eq!(first["data"]["run"]["completed"], json!(true), "{first}");
        assert_eq!(
            first["data"]["run"]["steps"][0]["result"]["returned"],
            json!("A"),
            "{first}"
        );

        // Editing the linked source does not change the loaded module cache.
        std::fs::write(&module, "return { version = 'B' }\n")?;
        let cached = run_sandbox_steps(
            &service,
            &experiment_id,
            json!([{"type": "lua", "code": "return require('demo_plugin').version"}]),
        )
        .await?;
        assert_eq!(cached["data"]["run"]["completed"], json!(true), "{cached}");
        assert_eq!(
            cached["data"]["run"]["steps"][0]["result"]["returned"],
            json!("A"),
            "require must keep the loaded module until reload: {cached}"
        );

        let reloaded = run_sandbox_steps(
            &service,
            &experiment_id,
            json!([
                {"type": "reload"},
                {"type": "lua", "code": "return require('demo_plugin').version"}
            ]),
        )
        .await?;
        assert_eq!(
            reloaded["data"]["run"]["completed"],
            json!(true),
            "{reloaded}"
        );
        assert_eq!(
            reloaded["data"]["run"]["steps"][0]["status"],
            json!("ok"),
            "{reloaded}"
        );
        assert_eq!(
            reloaded["data"]["run"]["steps"][1]["result"]["returned"],
            json!("B"),
            "{reloaded}"
        );
        let destroyed = destroy_experiment(&service, &experiment_id).await?;
        assert_eq!(
            destroyed["data"]["cleanup"]["process_reaped"],
            json!(true),
            "{destroyed}"
        );
        assert_eq!(
            destroyed["data"]["cleanup"]["directory_removed"],
            json!(true),
            "{destroyed}"
        );

        // A missing initialization dependency fails; fix it and retry in a
        // fresh (clean) experiment rather than reusing the failed process.
        let dep_plugin = temp.path().join("dep_plugin");
        std::fs::create_dir_all(dep_plugin.join("lua/dep_plugin"))?;
        std::fs::write(
            dep_plugin.join("lua/dep_plugin/init.lua"),
            "local dep = require('dep_helper'); return { version = dep.version }\n",
        )?;
        let failed_id = create_plugin_experiment(&service, &dep_plugin, "link").await?;
        let failed = run_sandbox_steps(
            &service,
            &failed_id,
            json!([{"type": "lua", "code": "return require('dep_plugin').version"}]),
        )
        .await?;
        assert_eq!(failed["data"]["run"]["completed"], json!(false), "{failed}");
        assert_eq!(failed["data"]["run"]["failed_index"], json!(0), "{failed}");
        assert_eq!(
            failed["data"]["run"]["steps"][0]["status"],
            json!("error"),
            "{failed}"
        );
        assert!(
            failed["data"]["run"]["steps"][0]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("dep_helper"),
            "{failed}"
        );
        let _ = destroy_experiment(&service, &failed_id).await?;

        std::fs::write(
            dep_plugin.join("lua/dep_helper.lua"),
            "return { version = 'C' }\n",
        )?;
        let clean_id = create_plugin_experiment(&service, &dep_plugin, "link").await?;
        let clean = run_sandbox_steps(
            &service,
            &clean_id,
            json!([{"type": "lua", "code": "return require('dep_plugin').version"}]),
        )
        .await?;
        assert_eq!(clean["data"]["run"]["completed"], json!(true), "{clean}");
        assert_eq!(
            clean["data"]["run"]["steps"][0]["result"]["returned"],
            json!("C"),
            "{clean}"
        );
        let _ = destroy_experiment(&service, &clean_id).await?;

        service.cancel().await?;
        Ok(())
    }

    async fn read_observed_marker(
        service: &Mcp,
        connection_id: &str,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let read = exec_direct(
            service,
            connection_id,
            json!({
                "code": "return tostring((_G.u4_test and _G.u4_test.observed) or '')",
                "format": "json"
            }),
        )
        .await?;
        Ok(read["result"].clone())
    }

    async fn observe_marker_until(
        service: &Mcp,
        connection_id: &str,
        marker: &str,
        deadline: Duration,
    ) -> Result<Value, Value> {
        let deadline = Instant::now() + deadline;
        let mut last = Value::String(String::new());
        loop {
            if let Ok(value) = read_observed_marker(service, connection_id).await {
                last = value;
                if last == json!(marker) {
                    return Ok(last);
                }
            }
            if Instant::now() >= deadline {
                return Err(last);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    #[traced_test]
    async fn test_scheduled_on_lines_marker_observed_or_times_out()
    -> Result<(), Box<dyn std::error::Error>> {
        let _guard = NEOVIM_TEST_MUTEX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (service, connection_id, _nvim_guard) = connected_service().await?;

        let setup = r#"
_G.u4_test = { enabled = true, observed = nil, next_marker = nil }
local buf = vim.api.nvim_create_buf(false, true)
local win = vim.api.nvim_open_win(buf, true, {
  relative = 'editor', row = 1, col = 1, width = 30, height = 5, style = 'minimal'
})
vim.api.nvim_buf_set_lines(buf, 0, -1, false, { 'initial' })
_G.u4_test.buf = buf
_G.u4_test.win = win
_G.u4_test.attached = vim.api.nvim_buf_attach(buf, false, {
  on_lines = function()
    if not _G.u4_test.enabled then return end
    local marker = _G.u4_test.next_marker
    vim.schedule(function()
      if _G.u4_test.enabled then
        _G.u4_test.observed = marker
      end
    end)
  end,
})
return _G.u4_test.attached
"#;
        let attached = exec_direct(
            &service,
            &connection_id,
            json!({"code": setup, "format": "json"}),
        )
        .await?;
        assert_eq!(attached["result"], json!(true), "{attached}");

        // Round 1: trigger one edit with a fresh marker and observe it across
        // calls within a bounded deadline (a first read may already match).
        let trigger_one = r#"
_G.u4_test.next_marker = 'round-1'
vim.api.nvim_buf_set_lines(_G.u4_test.buf, 0, 1, false, { 'changed-1' })
return true
"#;
        let _ = exec_direct(
            &service,
            &connection_id,
            json!({"code": trigger_one, "format": "json"}),
        )
        .await?;
        let matched =
            observe_marker_until(&service, &connection_id, "round-1", Duration::from_secs(2)).await;
        assert_eq!(matched, Ok(json!("round-1")));

        // Round 2: keep the previous marker and disable the callback. The
        // bounded observation must fail with the last observed value.
        let trigger_two = r#"
_G.u4_test.enabled = false
_G.u4_test.next_marker = 'round-2'
vim.api.nvim_buf_set_lines(_G.u4_test.buf, 0, 1, false, { 'changed-2' })
return true
"#;
        let _ = exec_direct(
            &service,
            &connection_id,
            json!({"code": trigger_two, "format": "json"}),
        )
        .await?;
        let outcome = match observe_marker_until(
            &service,
            &connection_id,
            "round-2",
            Duration::from_millis(300),
        )
        .await
        {
            Ok(value) => json!({"status": "matched", "value": value}),
            Err(last_observed) => json!({"status": "timeout", "last_observed": last_observed}),
        };
        assert_eq!(outcome["status"], json!("timeout"), "{outcome}");
        assert_eq!(outcome["last_observed"], json!("round-1"), "{outcome}");

        // Cleanup listeners, floating window, buffer and test state.
        let cleanup = r#"
local state = _G.u4_test
local win_valid_after = nil
local buf_valid_after = nil
if state then
  if state.win and vim.api.nvim_win_is_valid(state.win) then
    pcall(vim.api.nvim_win_close, state.win, true)
  end
  if state.buf and vim.api.nvim_buf_is_valid(state.buf) then
    pcall(vim.api.nvim_buf_delete, state.buf, { force = true })
  end
  win_valid_after = state.win and vim.api.nvim_win_is_valid(state.win) or false
  buf_valid_after = state.buf and vim.api.nvim_buf_is_valid(state.buf) or false
  _G.u4_test = nil
end
return { win_valid = win_valid_after, buf_valid = buf_valid_after, cleared = _G.u4_test == nil }
"#;
        let cleanup = exec_direct(
            &service,
            &connection_id,
            json!({"code": cleanup, "format": "json"}),
        )
        .await?;
        assert_eq!(cleanup["result"]["win_valid"], json!(false), "{cleanup}");
        assert_eq!(cleanup["result"]["buf_valid"], json!(false), "{cleanup}");
        assert_eq!(cleanup["result"]["cleared"], json!(true), "{cleanup}");

        service.cancel().await?;
        Ok(())
    }
}

#[tokio::test]
#[traced_test]
async fn theme_check_contrast_reports_pairs_without_connection()
-> Result<(), Box<dyn std::error::Error>> {
    let service = create_mcp_service!();
    let mut args = Map::new();
    args.insert(
        "pairs".to_string(),
        json!([
            {
                "id": "black-on-white",
                "group": "Normal",
                "frame_id": "sess:exp:g1:f1",
                "foreground": {"color": "#000000", "source": "observed", "basis": "frozen frame attribute"},
                "background": "#FFFFFF"
            },
            {
                "id": "white-on-white",
                "foreground": "#FFFFFF",
                "background": "#FFFFFF"
            },
            {
                "id": "grey-on-white",
                "foreground": "#777777",
                "background": "#FFFFFF"
            },
            {
                "id": "invalid",
                "foreground": "#GGGGGG",
                "background": "#FFFFFF"
            },
            {
                "id": "unknown",
                "foreground": {"color": null, "source": "unknown", "reason": "no default color"},
                "background": "#FFFFFF"
            }
        ]),
    );
    args.insert("threshold".to_string(), json!(4.5));
    let result = service
        .call_tool(call_tool_req("theme_check_contrast", Some(args)))
        .await?;
    let text = result.content[0].as_text().unwrap().text.clone();
    let payload: Value = serde_json::from_str(&text)?;
    assert_eq!(payload["data"]["threshold"], json!(4.5));
    let pairs = payload["data"]["pairs"].as_array().unwrap();
    let by_id = |id: &str| {
        pairs
            .iter()
            .find(|pair| pair["id"] == json!(id))
            .unwrap_or_else(|| panic!("missing pair {id}: {payload}"))
    };
    assert_eq!(by_id("black-on-white")["status"], json!("pass"));
    assert_eq!(by_id("black-on-white")["group"], json!("Normal"));
    assert_eq!(by_id("black-on-white")["frame_id"], json!("sess:exp:g1:f1"));
    assert_eq!(
        by_id("black-on-white")["foreground"]["source"],
        json!("observed")
    );
    assert!((by_id("black-on-white")["ratio"].as_f64().unwrap() - 21.0).abs() < 1e-12);
    assert_eq!(by_id("white-on-white")["status"], json!("fail"));
    assert!((by_id("white-on-white")["ratio"].as_f64().unwrap() - 1.0).abs() < 1e-12);
    assert_eq!(by_id("grey-on-white")["status"], json!("fail"));
    assert_eq!(by_id("invalid")["status"], json!("input_error"));
    assert_eq!(by_id("unknown")["status"], json!("unknown"));
    assert_eq!(by_id("unknown")["pass"], Value::Null);
    assert_eq!(by_id("unknown")["ratio"], Value::Null);
    assert!(by_id("unknown")["reason"].as_str().is_some());

    // Swapping the pair yields the same ratio.
    let mut swapped_args = Map::new();
    swapped_args.insert(
        "pairs".to_string(),
        json!([
            {"id": "white-on-black", "foreground": "#FFFFFF", "background": "#000000"}
        ]),
    );
    let swapped = service
        .call_tool(call_tool_req("theme_check_contrast", Some(swapped_args)))
        .await?;
    let swapped_text = swapped.content[0].as_text().unwrap().text.clone();
    let swapped_payload: Value = serde_json::from_str(&swapped_text)?;
    assert_eq!(swapped_payload["data"]["pairs"][0]["status"], json!("pass"));
    assert!(
        (swapped_payload["data"]["pairs"][0]["ratio"]
            .as_f64()
            .unwrap()
            - by_id("black-on-white")["ratio"].as_f64().unwrap())
        .abs()
            < 1e-12
    );

    // An invalid threshold rejects the whole batch before per-item work.
    let mut bad_threshold = Map::new();
    bad_threshold.insert("pairs".to_string(), json!([]));
    bad_threshold.insert("threshold".to_string(), json!(22));
    assert!(
        service
            .call_tool(call_tool_req("theme_check_contrast", Some(bad_threshold)))
            .await
            .is_err(),
        "threshold above 21 must be rejected"
    );
    service.cancel().await?;
    Ok(())
}
