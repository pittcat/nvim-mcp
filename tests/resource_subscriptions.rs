use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use rmcp::{
    ClientHandler, RoleClient, ServiceExt,
    model::{
        CallToolRequestParams, ReadResourceRequestParams, ResourceUpdatedNotificationParam,
        SubscribeRequestParams, UnsubscribeRequestParams,
    },
    serde_json::{Value, json},
    service::NotificationContext,
    transport::TokioChildProcess,
};
use tokio::time::sleep;

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

#[derive(Clone)]
struct TestClient {
    updates: Arc<StdMutex<Vec<String>>>,
}

impl TestClient {
    fn new() -> Self {
        Self {
            updates: Arc::new(StdMutex::new(Vec::new())),
        }
    }

    fn updates(&self) -> Vec<String> {
        self.updates.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.updates.lock().unwrap().clear();
    }
}

impl ClientHandler for TestClient {
    async fn on_resource_updated(
        &self,
        params: ResourceUpdatedNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.updates.lock().unwrap().push(params.uri);
    }
}

struct Nvim {
    child: Child,
    socket: PathBuf,
}

impl Drop for Nvim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_nvim(temp: &Path, name: &str, cwd: &Path, file: &Path) -> Nvim {
    let socket = temp.join(name);
    let mut child = Command::new("nvim")
        .args(["-n", "-i", "NONE", "-u", "NONE", "--headless", "--listen"])
        .arg(&socket)
        .current_dir(cwd)
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start nvim");
    let started = Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = child.kill();
            panic!("nvim did not listen on {}", socket.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(150));
    Nvim { child, socket }
}

impl Nvim {
    fn socket(&self) -> String {
        self.socket.to_string_lossy().into_owned()
    }
}

fn call_tool_req(name: &str, arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams {
        name: name.to_string().into(),
        arguments: arguments.as_object().cloned(),
        meta: None,
        task: None,
    }
}

fn tool_json(result: &rmcp::model::CallToolResult) -> Value {
    let text = result
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|text| text.text.as_str())
        .unwrap_or("");
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
}

async fn connect_session(
    target: &str,
) -> Result<
    (
        rmcp::service::RunningService<RoleClient, TestClient>,
        TestClient,
        String,
    ),
    Box<dyn std::error::Error>,
> {
    let handler = TestClient::new();
    let command = Command::new(BIN);
    let command = tokio::process::Command::from(command);
    let mut command = command;
    command.arg("--connect").arg("manual");
    let transport = TokioChildProcess::new(command)?;
    let service = handler.clone().serve(transport).await?;
    let result = service
        .call_tool(call_tool_req("connect", json!({ "target": target })))
        .await?;
    let payload = tool_json(&result);
    let connection_id = payload["connection_id"]
        .as_str()
        .unwrap_or_else(|| panic!("connect failed: {payload}"))
        .to_string();
    Ok((service, handler, connection_id))
}

async fn wait_for_update(handler: &TestClient, uri: &str, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if handler.updates().iter().any(|value| value == uri) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn stdio_subscriptions_notify_read_reread_and_cleanup()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::TempDir::new()?;
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project)?;
    let project = std::fs::canonicalize(project)?;
    let file = project.join("events.txt");
    std::fs::write(&file, "one\ntwo\nthree\n")?;
    let nvim = start_nvim(temp.path(), "stdio.sock", &project, &file);

    let (service, handler, connection_id) = connect_session(&nvim.socket()).await?;

    // Every connection exposes the five subscribable resources.
    let resources = service.list_resources(None).await?;
    let uris: Vec<String> = resources
        .resources
        .iter()
        .map(|resource| resource.raw.uri.clone())
        .collect();
    let expected: Vec<String> = ["session", "buffers", "diagnostics", "quickfix", "selection"]
        .iter()
        .map(|kind| format!("nvim-{kind}://{connection_id}"))
        .collect();
    for uri in &expected {
        assert!(uris.contains(uri), "missing resource {uri} in {uris:?}");
    }

    // All five resources are readable without subscribing.
    for uri in &expected {
        let result = service
            .read_resource(ReadResourceRequestParams {
                meta: None,
                uri: uri.clone(),
            })
            .await?;
        let text = result
            .contents
            .first()
            .and_then(|content| match content {
                rmcp::model::ResourceContents::TextResourceContents { text, .. } => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .unwrap_or("");
        let value: Value = serde_json::from_str(text)?;
        assert!(value["resource_kind"].is_string(), "{value}");
    }

    let selection_uri = format!("nvim-selection://{connection_id}");
    let diagnostics_uri = format!("nvim-diagnostics://{connection_id}");
    let quickfix_uri = format!("nvim-quickfix://{connection_id}");
    let session_uri = format!("nvim-session://{connection_id}");
    for uri in [&selection_uri, &quickfix_uri, &session_uri] {
        service
            .subscribe(SubscribeRequestParams {
                meta: None,
                uri: uri.clone(),
            })
            .await?;
    }
    // Duplicate subscribe is idempotent.
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: selection_uri.clone(),
        })
        .await?;

    // Cursor movement triggers a selection notification.
    service
        .call_tool(call_tool_req(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "vim.api.nvim_win_set_cursor(0, { 2, 0 })"
            }),
        ))
        .await?;
    assert!(
        wait_for_update(&handler, &selection_uri, Duration::from_secs(2)).await,
        "no selection update: {:?}",
        handler.updates()
    );
    let read = service
        .read_resource(ReadResourceRequestParams {
            meta: None,
            uri: selection_uri.clone(),
        })
        .await?;
    let text = match &read.contents[0] {
        rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => String::new(),
    };
    let value: Value = serde_json::from_str(&text)?;
    assert_eq!(value["cursor"]["line"], 1);

    // Diagnostics events notify and the resource reflects the new state.
    // Subscribe before triggering the change.
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: diagnostics_uri.clone(),
        })
        .await?;
    assert!(
        !wait_for_update(&handler, &diagnostics_uri, Duration::from_millis(200)).await,
        "subscribe must not emit a spurious initial update"
    );
    service
        .call_tool(call_tool_req(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "vim.diagnostic.set(vim.api.nvim_create_namespace('sub-test'), 0, {{ lnum = 0, col = 0, message = 'err2', severity = 2 }})"
            }),
        ))
        .await?;
    assert!(
        wait_for_update(&handler, &diagnostics_uri, Duration::from_secs(2)).await,
        "no diagnostics update: {:?}",
        handler.updates()
    );

    // Active publish_findings invalidates Quickfix promptly and resource read
    // returns the new list.
    service
        .call_tool(call_tool_req(
            "publish_findings",
            json!({
                "connection_id": connection_id,
                "title": "sub-review",
                "findings": [{
                    "path": file.to_string_lossy(),
                    "line": 0,
                    "message": "finding"
                }]
            }),
        ))
        .await?;
    assert!(
        wait_for_update(&handler, &quickfix_uri, Duration::from_secs(2)).await,
        "no quickfix update: {:?}",
        handler.updates()
    );
    let qf_read = service
        .read_resource(ReadResourceRequestParams {
            meta: None,
            uri: quickfix_uri.clone(),
        })
        .await?;
    let text = match &qf_read.contents[0] {
        rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => String::new(),
    };
    let qf_value: Value = serde_json::from_str(&text)?;
    assert_eq!(qf_value["size"], 1);
    assert_eq!(qf_value["title"], "sub-review");

    // Burst input is coalesced and final snapshot matches the last state.
    for line in 0..20 {
        service
            .call_tool(call_tool_req(
                "exec_lua",
                json!({
                    "connection_id": connection_id,
                    "code": format!("vim.api.nvim_win_set_cursor(0, {{ {}, 0 }})", (line % 3) + 1)
                }),
            ))
            .await?;
    }
    service
        .call_tool(call_tool_req(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "vim.api.nvim_win_set_cursor(0, { 3, 1 })"
            }),
        ))
        .await?;
    sleep(Duration::from_millis(250)).await;
    let read = service
        .read_resource(ReadResourceRequestParams {
            meta: None,
            uri: selection_uri.clone(),
        })
        .await?;
    let text = match &read.contents[0] {
        rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
        _ => String::new(),
    };
    let value: Value = serde_json::from_str(&text)?;
    assert_eq!(value["cursor"]["line"], 2);
    assert_eq!(value["cursor"]["column"], 1);

    // Unsubscribe stops notifications for that resource only.
    handler.clear();
    service
        .unsubscribe(UnsubscribeRequestParams {
            meta: None,
            uri: selection_uri.clone(),
        })
        .await?;
    service
        .call_tool(call_tool_req(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "vim.api.nvim_win_set_cursor(0, { 1, 0 })"
            }),
        ))
        .await?;
    sleep(Duration::from_millis(250)).await;
    assert!(
        !handler.updates().iter().any(|uri| uri == &selection_uri),
        "unsubscribed resource still notified: {:?}",
        handler.updates()
    );
    // Quickfix subscription still works after another unsubscribe.
    service
        .call_tool(call_tool_req(
            "publish_findings",
            json!({
                "connection_id": connection_id,
                "title": "second",
                "findings": [{
                    "path": file.to_string_lossy(),
                    "line": 1,
                    "message": "finding2"
                }]
            }),
        ))
        .await?;
    assert!(
        wait_for_update(&handler, &quickfix_uri, Duration::from_secs(2)).await,
        "quickfix subscription broke after other unsubscribe"
    );
    // Repeated unsubscribe is idempotent.
    service
        .unsubscribe(UnsubscribeRequestParams {
            meta: None,
            uri: selection_uri.clone(),
        })
        .await?;
    assert!(
        service
            .subscribe(SubscribeRequestParams {
                meta: None,
                uri: "nvim-session://wrong".to_string(),
            })
            .await
            .is_err()
    );

    // Disconnecting cleans tasks and target autocmds/timers.
    service
        .call_tool(call_tool_req(
            "disconnect",
            json!({ "connection_id": connection_id }),
        ))
        .await?;
    service.cancel().await?;

    let (inspect, _, inspect_id) = connect_session(&nvim.socket()).await?;
    let channels = inspect
        .call_tool(call_tool_req(
            "exec_lua",
            json!({
                "connection_id": inspect_id,
                "code": "local s=package.loaded['nvim_mcp.events_state']; return s and vim.tbl_count(s.channels) or 0",
                "format": "json"
            }),
        ))
        .await?;
    let channels = tool_json(&channels);
    assert_eq!(
        channels["result"], 0,
        "target channel state not cleaned: {channels}"
    );
    inspect.cancel().await?;
    Ok(())
}

struct HttpServer {
    child: Child,
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    listener.local_addr().unwrap().port()
}

async fn start_http_server(port: u16, target: &str) -> HttpServer {
    let child = Command::new(BIN)
        .args([
            "--http-port",
            &port.to_string(),
            "--http-host",
            "127.0.0.1",
            "--connect",
            target,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start http server");
    let started = Instant::now();
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            panic!("http server did not listen on {port}");
        }
        sleep(Duration::from_millis(50)).await;
    }
    HttpServer { child }
}

async fn http_post(
    client: &reqwest::Client,
    url: &str,
    session_id: Option<&str>,
    body: Value,
) -> Result<reqwest::Response, Box<dyn std::error::Error>> {
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(sid) = session_id {
        request = request.header("mcp-session-id", sid);
    }
    Ok(request.body(body.to_string()).send().await?)
}

async fn http_init(
    client: &reqwest::Client,
    url: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let response = http_post(
        client,
        url,
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "subscription-test", "version": "1.0"}
            }
        }),
    )
    .await?;
    assert_eq!(response.status(), 200);
    let session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .expect("session id header")
        .to_string();
    let _ = response.text().await?;
    let response = http_post(
        client,
        url,
        Some(&session_id),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await?;
    assert_eq!(response.status(), 202);
    Ok(session_id)
}

fn extract_rpc_json(body: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(body.trim()) {
        return Some(value);
    }
    body.lines().rev().find_map(|line| {
        let data = line.strip_prefix("data:")?.trim();
        serde_json::from_str(data).ok()
    })
}

async fn http_tool(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
    name: &str,
    arguments: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let response = http_post(
        client,
        url,
        Some(session_id),
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }),
    )
    .await?;
    assert_eq!(response.status(), 200);
    let body = response.text().await?;
    let rpc = extract_rpc_json(&body).unwrap_or_else(|| panic!("bad RPC body: {body}"));
    let text = rpc["result"]["content"][0]["text"].as_str().unwrap_or("");
    Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())))
}

async fn http_subscribe(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
    uri: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let response = http_post(
        client,
        url,
        Some(session_id),
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "resources/subscribe",
            "params": {"uri": uri}
        }),
    )
    .await?;
    assert_eq!(response.status(), 200);
    let body = response.text().await?;
    let rpc = extract_rpc_json(&body).unwrap_or_else(|| panic!("bad subscribe body: {body}"));
    assert!(rpc.get("error").is_none(), "subscribe failed: {rpc}");
    Ok(())
}

async fn http_subscribe_attempt(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
    uri: &str,
) -> Result<(), String> {
    let response = http_post(
        client,
        url,
        Some(session_id),
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "resources/subscribe",
            "params": {"uri": uri}
        }),
    )
    .await
    .map_err(|error| error.to_string())?;
    let body = response.text().await.map_err(|error| error.to_string())?;
    let rpc = extract_rpc_json(&body).ok_or_else(|| body.clone())?;
    if let Some(error) = rpc.get("error") {
        return Err(error.to_string());
    }
    Ok(())
}

async fn http_unsubscribe(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
    uri: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let response = http_post(
        client,
        url,
        Some(session_id),
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "resources/unsubscribe",
            "params": {"uri": uri}
        }),
    )
    .await?;
    assert_eq!(response.status(), 200);
    let body = response.text().await?;
    let rpc = extract_rpc_json(&body).unwrap_or_else(|| panic!("bad unsubscribe body: {body}"));
    assert!(rpc.get("error").is_none(), "unsubscribe failed: {rpc}");
    Ok(())
}

fn spawn_sse_collector(
    response: reqwest::Response,
) -> (Arc<StdMutex<String>>, tokio::task::JoinHandle<()>) {
    let body = Arc::new(StdMutex::new(String::new()));
    let captured = Arc::clone(&body);
    let handle = tokio::spawn(async move {
        let mut stream = response;
        while let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_secs(10), stream.chunk()).await
        {
            captured
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&chunk));
        }
    });
    (body, handle)
}

async fn wait_body(body: &Arc<StdMutex<String>>, needle: &str, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if body.lock().unwrap().contains(needle) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(25)).await;
    }
}

async fn start_manual_service() -> Result<
    (
        rmcp::service::RunningService<RoleClient, TestClient>,
        TestClient,
    ),
    Box<dyn std::error::Error>,
> {
    let handler = TestClient::new();
    let command = Command::new(BIN);
    let command = tokio::process::Command::from(command);
    let mut command = command;
    command.arg("--connect").arg("manual");
    let transport = TokioChildProcess::new(command)?;
    let service = handler.clone().serve(transport).await?;
    Ok((service, handler))
}

fn encode_segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn sandbox_screen_uri(id: &str) -> String {
    format!("nvim://sandbox/{}/screen", encode_segment(id))
}

fn sandbox_frame_uri(id: &str, frame_id: &str) -> String {
    format!(
        "nvim://sandbox/{}/frames/{}",
        encode_segment(id),
        encode_segment(frame_id)
    )
}

async fn sandbox_call_raw(
    service: &rmcp::service::RunningService<RoleClient, TestClient>,
    arguments: Value,
) -> Result<Value, Value> {
    match service
        .call_tool(call_tool_req("debug_sandbox", arguments))
        .await
    {
        Ok(result) => Ok(tool_json(&result)),
        Err(error) => Err(Value::String(error.to_string())),
    }
}

async fn sandbox_call(
    service: &rmcp::service::RunningService<RoleClient, TestClient>,
    arguments: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    sandbox_call_raw(service, arguments)
        .await
        .map_err(|error| format!("sandbox call failed: {error}").into())
}

async fn read_uri_text(
    service: &rmcp::service::RunningService<RoleClient, TestClient>,
    uri: &str,
) -> Result<Value, String> {
    let result = service
        .read_resource(ReadResourceRequestParams {
            meta: None,
            uri: uri.to_string(),
        })
        .await
        .map_err(|error| error.to_string())?;
    let text = result
        .contents
        .first()
        .and_then(|content| match content {
            rmcp::model::ResourceContents::TextResourceContents { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .ok_or_else(|| "missing text content".to_string())?;
    serde_json::from_str(text).map_err(|error| error.to_string())
}

async fn create_sandbox(
    service: &rmcp::service::RunningService<RoleClient, TestClient>,
    backend: &str,
    cols: u16,
    rows: u16,
    ttl_ms: Option<u64>,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut args = json!({
        "action": "create",
        "mode": "clean",
        "ui_backend": backend,
        "cols": cols,
        "rows": rows
    });
    if let Some(ttl) = ttl_ms {
        args["ttl_ms"] = json!(ttl);
    }
    let created = sandbox_call(service, args).await?;
    Ok(created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string())
}

async fn http_read_resource(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
    uri: &str,
) -> Result<Value, Value> {
    let response = http_post(
        client,
        url,
        Some(session_id),
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "resources/read",
            "params": {"uri": uri}
        }),
    )
    .await
    .map_err(|error| Value::String(error.to_string()))?;
    let body = response
        .text()
        .await
        .map_err(|error| Value::String(error.to_string()))?;
    let rpc = extract_rpc_json(&body).ok_or_else(|| Value::String(body.clone()))?;
    if let Some(error) = rpc.get("error") {
        return Err(error.clone());
    }
    let text = rpc["result"]["contents"][0]["text"]
        .as_str()
        .ok_or_else(|| Value::String("missing resource text".to_string()))?;
    serde_json::from_str(text).map_err(|error| Value::String(error.to_string()))
}

async fn http_list_resources(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
    id: u64,
) -> Result<Vec<Value>, Value> {
    let response = http_post(
        client,
        url,
        Some(session_id),
        json!({"jsonrpc": "2.0", "id": id, "method": "resources/list"}),
    )
    .await
    .map_err(|error| Value::String(error.to_string()))?;
    let body = response
        .text()
        .await
        .map_err(|error| Value::String(error.to_string()))?;
    let rpc = extract_rpc_json(&body).ok_or_else(|| Value::String(body.clone()))?;
    if let Some(error) = rpc.get("error") {
        return Err(error.clone());
    }
    Ok(rpc["result"]["resources"]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

async fn open_sse(
    client: &reqwest::Client,
    url: &str,
    session_id: &str,
) -> Result<reqwest::Response, Box<dyn std::error::Error>> {
    let response = client
        .get(url)
        .header("Accept", "text/event-stream")
        .header("mcp-session-id", session_id)
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    Ok(response)
}

fn move_cursor(socket: &Path, row: u32, col: u32) {
    let lua = format!(
        "vim.api.nvim_win_set_cursor(0, {{{},{}}}); return 1",
        row, col
    );
    let expr = format!("luaeval({})", json!(format!("(function() {lua} end)()")));
    let output = Command::new("nvim")
        .args([
            "--headless",
            "--server",
            socket.to_str().unwrap(),
            "--remote-expr",
            &expr,
        ])
        .output()
        .expect("remote cursor move");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn http_sessions_isolate_subscriptions_and_replacement_does_not_inherit()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::TempDir::new()?;
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project)?;
    let project = std::fs::canonicalize(project)?;
    let file = project.join("http.txt");
    std::fs::write(&file, "one\ntwo\nthree\n")?;
    let socket = temp.path().join("http.sock");
    let nvim = start_nvim(temp.path(), "http.sock", &project, &file);

    let port = free_port();
    let _server = start_http_server(port, &nvim.socket()).await;
    let base = format!("http://127.0.0.1:{port}");
    let url = format!("{base}/mcp");
    let client = reqwest::Client::builder().no_proxy().build()?;

    let session_a = http_init(&client, &url).await?;
    let session_b = http_init(&client, &url).await?;
    let status = http_tool(&client, &url, &session_a, 2, "connection_status", json!({})).await?;
    let connection_id = status["connections"][0]["connection_id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing connection_id: {status}"))
        .to_string();
    let selection_uri = format!("nvim-selection://{connection_id}");

    http_subscribe(&client, &url, &session_a, 3, &selection_uri).await?;
    http_subscribe(&client, &url, &session_b, 3, &selection_uri).await?;
    let (body_a, handle_a) = spawn_sse_collector(open_sse(&client, &url, &session_a).await?);
    let (body_b, handle_b) = spawn_sse_collector(open_sse(&client, &url, &session_b).await?);

    http_tool(
        &client,
        &url,
        &session_a,
        4,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "vim.api.nvim_win_set_cursor(0, { 2, 0 })"
        }),
    )
    .await?;
    assert!(
        wait_body(&body_a, &selection_uri, Duration::from_secs(2)).await,
        "session A did not receive update"
    );
    assert!(
        wait_body(&body_b, &selection_uri, Duration::from_secs(2)).await,
        "session B did not receive update"
    );

    // Unsubscribing B does not affect A.
    body_a.lock().unwrap().clear();
    body_b.lock().unwrap().clear();
    http_unsubscribe(&client, &url, &session_b, 5, &selection_uri).await?;
    http_tool(
        &client,
        &url,
        &session_a,
        6,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "vim.api.nvim_win_set_cursor(0, { 3, 0 })"
        }),
    )
    .await?;
    assert!(
        wait_body(&body_a, &selection_uri, Duration::from_secs(2)).await,
        "session A stopped receiving after B unsubscribed"
    );
    sleep(Duration::from_millis(350)).await;
    assert!(
        !body_b.lock().unwrap().contains(&selection_uri),
        "unsubscribed session B still received update: {}",
        body_b.lock().unwrap()
    );

    // Resubscribe B, then replace the process at the same address. Neither
    // existing session may inherit events from the new process.
    http_subscribe(&client, &url, &session_b, 7, &selection_uri).await?;
    body_a.lock().unwrap().clear();
    body_b.lock().unwrap().clear();
    drop(nvim);
    sleep(Duration::from_millis(200)).await;
    let _ = std::fs::remove_file(&socket);
    let replacement = start_nvim(temp.path(), "http.sock", &project, &file);
    move_cursor(&replacement.socket, 2, 0);
    sleep(Duration::from_millis(500)).await;
    assert!(
        !body_a.lock().unwrap().contains(&selection_uri),
        "session A inherited events from replacement process"
    );
    assert!(
        !body_b.lock().unwrap().contains(&selection_uri),
        "session B inherited events from replacement process"
    );

    // Explicitly rebinding the target installs a new generation and cancels
    // old subscriptions; a fresh subscribe receives new-process events.
    let rebound = http_tool(
        &client,
        &url,
        &session_a,
        8,
        "connect",
        json!({ "target": replacement.socket() }),
    )
    .await?;
    let new_connection_id = rebound["connection_id"]
        .as_str()
        .unwrap_or_else(|| panic!("rebind failed: {rebound}"));
    let new_uri = format!("nvim-selection://{new_connection_id}");
    assert_eq!(new_connection_id, connection_id);
    body_a.lock().unwrap().clear();
    move_cursor(&replacement.socket, 1, 0);
    sleep(Duration::from_millis(400)).await;
    assert!(
        !body_a.lock().unwrap().contains(&new_uri),
        "old subscription survived connection replacement"
    );
    http_subscribe(&client, &url, &session_a, 9, &new_uri).await?;
    body_a.lock().unwrap().clear();
    move_cursor(&replacement.socket, 2, 0);
    assert!(
        wait_body(&body_a, &new_uri, Duration::from_secs(2)).await,
        "resubscribed session did not receive new process update"
    );
    assert!(
        !body_b.lock().unwrap().contains(&new_uri),
        "session B received new process event after replacement"
    );

    body_a.lock().unwrap().clear();
    move_cursor(&replacement.socket, 3, 0);
    sleep(Duration::from_millis(300)).await;
    assert!(
        !body_b.lock().unwrap().contains(&new_uri),
        "unbound session B inherited replacement events"
    );

    handle_a.abort();
    handle_b.abort();
    Ok(())
}

#[tokio::test]
async fn c4_c6_c7_sandbox_screen_resources_and_subscriptions_stdio()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, handler) = start_manual_service().await?;
    let id = create_sandbox(&service, "persistent", 30, 8, None).await?;
    let temp = create_sandbox(&service, "temporary", 30, 8, None).await?;
    let screen_uri = sandbox_screen_uri(&id);
    let temp_uri = sandbox_screen_uri(&temp);

    let resources = service.list_resources(None).await?;
    let uris: Vec<String> = resources
        .resources
        .iter()
        .map(|resource| resource.raw.uri.clone())
        .collect();
    assert!(uris.contains(&screen_uri), "{uris:?}");
    assert!(!uris.contains(&temp_uri), "temporary must not be listed");
    let templates = service.list_resource_templates(None).await?;
    let template_uris: Vec<String> = templates
        .resource_templates
        .iter()
        .map(|template| template.raw.uri_template.clone())
        .collect();
    let encoded_id = encode_segment(&id);
    assert!(
        template_uris
            .iter()
            .any(|uri| uri == &format!("nvim://sandbox/{encoded_id}/screen")),
        "{template_uris:?}"
    );
    assert!(
        template_uris
            .iter()
            .any(|uri| uri == &format!("nvim://sandbox/{encoded_id}/frames/{{frame_id}}")),
        "{template_uris:?}"
    );

    // C4: current screen read is read-only, static reads keep one reference,
    // and historical frame URIs still return their original frame.
    let first = read_uri_text(&service, &screen_uri).await?;
    assert_eq!(first["backend"], json!("persistent"));
    assert_eq!(first["resource_kind"], json!("screen"));
    let frame1 = first["frame_id"].as_str().unwrap().to_string();
    let second = read_uri_text(&service, &screen_uri).await?;
    assert_eq!(
        second["frame_id"],
        json!(frame1),
        "static read added history"
    );

    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [
                {"type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'ONE'}); return true"},
                {"type": "screen"}
            ]
        }),
    )
    .await?;
    let changed = read_uri_text(&service, &screen_uri).await?;
    let frame2 = changed["frame_id"].as_str().unwrap().to_string();
    assert_ne!(frame1, frame2);
    assert!(
        changed["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line.as_str() == Some("ONE"))
    );
    let old = read_uri_text(&service, &sandbox_frame_uri(&id, &frame1)).await?;
    assert_eq!(old["frame_id"], json!(frame1));
    assert!(
        !old["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line.as_str() == Some("ONE")),
        "historical frame changed: {old}"
    );

    // Malformed paths and double encoding never resolve.
    for bad in [
        format!("{screen_uri}/extra"),
        sandbox_frame_uri(&id, "missing-frame"),
        format!(
            "nvim://sandbox/{}/frames/{}",
            encoded_id,
            encode_segment("sess%3Aexp")
        ),
        format!("nvim://sandbox/{encoded_id}/screen?x=1"),
    ] {
        assert!(
            read_uri_text(&service, &bad).await.is_err(),
            "malformed URI resolved: {bad}"
        );
    }
    // Fixed frames reject subscription.
    assert!(
        service
            .subscribe(SubscribeRequestParams {
                meta: None,
                uri: sandbox_frame_uri(&id, &frame1),
            })
            .await
            .is_err()
    );

    // C6: duplicate subscribe shares one listener, static screens produce no
    // duplicate notifications, and changes coalesce with a final notification.
    handler.clear();
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    sleep(Duration::from_millis(180)).await;
    assert!(
        handler.updates().is_empty(),
        "subscribe emitted spurious update: {:?}",
        handler.updates()
    );
    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [{"type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'TWO'}); return true"}]
        }),
    )
    .await?;
    assert!(
        wait_for_update(&handler, &screen_uri, Duration::from_secs(2)).await,
        "no screen update: {:?}",
        handler.updates()
    );
    let count_after_two = handler
        .updates()
        .iter()
        .filter(|uri| *uri == &screen_uri)
        .count();
    sleep(Duration::from_millis(400)).await;
    assert_eq!(
        handler
            .updates()
            .iter()
            .filter(|uri| *uri == &screen_uri)
            .count(),
        count_after_two,
        "static screen repeated notifications: {:?}",
        handler.updates()
    );

    let before_burst = handler
        .updates()
        .iter()
        .filter(|uri| *uri == &screen_uri)
        .count();
    let burst = "for i=1,100 do vim.api.nvim_buf_set_lines(0, 0, -1, false, {'BURST-' .. i}); vim.cmd('redraw') end; return true";
    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [{"type": "lua", "code": burst}]
        }),
    )
    .await?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let count = handler
            .updates()
            .iter()
            .filter(|uri| *uri == &screen_uri)
            .count();
        if count > before_burst {
            break;
        }
        if Instant::now() >= deadline {
            panic!("no coalesced burst update: {:?}", handler.updates());
        }
        sleep(Duration::from_millis(25)).await;
    }
    // The final resource read matches the final screen state.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let final_screen = read_uri_text(&service, &screen_uri).await?;
        let text = final_screen["lines"]
            .as_array()
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if text.contains("BURST-100") || Instant::now() >= deadline {
            assert!(text.contains("BURST-100"), "final screen: {text:?}");
            for key in [
                "attributes",
                "grid_default_colors",
                "grid_background",
                "color_table",
            ] {
                assert!(
                    final_screen.get(key).is_none(),
                    "screen resource must not add color payload {key}: {final_screen}"
                );
            }
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }

    // Unsubscribe stops notifications for that URI.
    service
        .unsubscribe(UnsubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    handler.clear();
    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [{"type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'AFTER-UNSUB'}); return true"}]
        }),
    )
    .await?;
    sleep(Duration::from_millis(400)).await;
    assert!(
        !handler.updates().iter().any(|uri| uri == &screen_uri),
        "unsubscribed resource notified: {:?}",
        handler.updates()
    );

    // C7: destroy stops the watcher and invalidates screen reads.
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    handler.clear();
    sandbox_call(&service, json!({"action": "destroy", "experiment_id": id})).await?;
    sleep(Duration::from_millis(350)).await;
    assert!(
        !handler.updates().iter().any(|uri| uri == &screen_uri),
        "destroyed sandbox still notified: {:?}",
        handler.updates()
    );
    assert!(read_uri_text(&service, &screen_uri).await.is_err());
    let resources = service.list_resources(None).await?;
    assert!(
        !resources
            .resources
            .iter()
            .any(|resource| resource.raw.uri == screen_uri)
    );

    // C7: TTL expiry releases the watcher and the resource.
    let ttl_id = create_sandbox(&service, "persistent", 30, 8, Some(200)).await?;
    let ttl_uri = sandbox_screen_uri(&ttl_id);
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: ttl_uri.clone(),
        })
        .await?;
    handler.clear();
    sleep(Duration::from_millis(350)).await;
    let _ = sandbox_call(&service, json!({"action": "list"})).await?;
    sleep(Duration::from_millis(250)).await;
    assert!(read_uri_text(&service, &ttl_uri).await.is_err());
    assert!(
        !handler.updates().iter().any(|uri| uri == &ttl_uri),
        "expired sandbox notified: {:?}",
        handler.updates()
    );

    let _ = sandbox_call(
        &service,
        json!({"action": "destroy", "experiment_id": temp}),
    )
    .await;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn c4_c6_c7_pty_screen_resource_read_fixed_frame_and_subscription()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, handler) = start_manual_service().await?;
    let id = create_sandbox(&service, "pty", 40, 12, None).await?;
    let screen_uri = sandbox_screen_uri(&id);
    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [
                {"type": "keys", "keys": "iPTY-SCREEN<Esc>"},
                {"type": "screen_wait", "condition": "text_present", "text": "PTY-SCREEN", "timeout_ms": 2000}
            ]
        }),
    )
    .await?;
    let first = read_uri_text(&service, &screen_uri).await?;
    assert_eq!(first["backend"], json!("pty"));
    assert_eq!(first["resource_kind"], json!("screen"));
    let frame1 = first["frame_id"].as_str().unwrap().to_string();
    let text = first["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("PTY-SCREEN"), "{first}");
    let fixed = read_uri_text(&service, &sandbox_frame_uri(&id, &frame1)).await?;
    assert_eq!(fixed["frame_id"], json!(frame1));
    assert_eq!(fixed["resource_kind"], json!("frame"));
    assert!(
        service
            .subscribe(SubscribeRequestParams {
                meta: None,
                uri: sandbox_frame_uri(&id, &frame1),
            })
            .await
            .is_err()
    );

    // Let any trailing terminal redraw finish before treating the screen as static.
    sleep(Duration::from_millis(250)).await;
    handler.clear();
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    sleep(Duration::from_millis(180)).await;
    assert!(
        handler.updates().is_empty(),
        "pty subscribe emitted spurious update: {:?}",
        handler.updates()
    );
    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [
                {"type": "keys", "keys": "gg0iNEXT<Esc>"},
                {"type": "screen_wait", "condition": "text_present", "text": "NEXT", "timeout_ms": 2000}
            ]
        }),
    )
    .await?;
    assert!(
        wait_for_update(&handler, &screen_uri, Duration::from_secs(2)).await,
        "pty screen update missing: {:?}",
        handler.updates()
    );
    let changed = read_uri_text(&service, &screen_uri).await?;
    let frame2 = changed["frame_id"].as_str().unwrap().to_string();
    assert_ne!(frame1, frame2);
    let old = read_uri_text(&service, &sandbox_frame_uri(&id, &frame1)).await?;
    assert_eq!(old["frame_id"], json!(frame1));
    assert!(
        !old["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n")
            .contains("NEXT"),
        "fixed PTY frame changed: {old}"
    );
    service
        .unsubscribe(UnsubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    sandbox_call(&service, json!({"action": "destroy", "experiment_id": id})).await?;
    assert!(read_uri_text(&service, &screen_uri).await.is_err());

    // Resource reads must not renew TTL.
    let ttl_id = create_sandbox(&service, "pty", 40, 12, Some(500)).await?;
    let ttl_uri = sandbox_screen_uri(&ttl_id);
    sleep(Duration::from_millis(250)).await;
    let _ = read_uri_text(&service, &ttl_uri).await?;
    sleep(Duration::from_millis(320)).await;
    let _ = sandbox_call(&service, json!({"action": "list"})).await?;
    assert!(
        read_uri_text(&service, &ttl_uri).await.is_err(),
        "screen read renewed sandbox TTL"
    );
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a desktop session with Kitty; run on the controlled desktop runners"]
async fn c4_c6_c7_kitty_screen_resource_read_and_subscription()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, handler) = start_manual_service().await?;
    let id = create_sandbox(&service, "kitty", 50, 12, None).await?;
    let screen_uri = sandbox_screen_uri(&id);
    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [
                {"type": "keys", "keys": "iKITTY-RES<Esc>"},
                {"type": "screen_wait", "condition": "text_present", "text": "KITTY-RES", "timeout_ms": 3000}
            ]
        }),
    )
    .await?;
    sleep(Duration::from_millis(250)).await;
    let first = read_uri_text(&service, &screen_uri).await?;
    assert_eq!(first["backend"], json!("kitty"));
    assert_eq!(first["resource_kind"], json!("screen"));
    let frame1 = first["frame_id"].as_str().unwrap().to_string();
    let fixed = read_uri_text(&service, &sandbox_frame_uri(&id, &frame1)).await?;
    assert_eq!(fixed["frame_id"], json!(frame1));
    handler.clear();
    service
        .subscribe(SubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    sleep(Duration::from_millis(180)).await;
    assert!(
        handler.updates().is_empty(),
        "kitty subscribe emitted spurious update: {:?}",
        handler.updates()
    );
    sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [
                {"type": "keys", "keys": "gg0iKITTY-NEXT<Esc>"},
                {"type": "screen_wait", "condition": "text_present", "text": "KITTY-NEXT", "timeout_ms": 3000}
            ]
        }),
    )
    .await?;
    assert!(
        wait_for_update(&handler, &screen_uri, Duration::from_secs(3)).await,
        "kitty screen update missing: {:?}",
        handler.updates()
    );
    let changed = read_uri_text(&service, &screen_uri).await?;
    assert_ne!(changed["frame_id"], json!(frame1));
    service
        .unsubscribe(UnsubscribeRequestParams {
            meta: None,
            uri: screen_uri.clone(),
        })
        .await?;
    sandbox_call(&service, json!({"action": "destroy", "experiment_id": id})).await?;
    assert!(read_uri_text(&service, &screen_uri).await.is_err());
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a desktop session with Kitty; run on the controlled desktop runners"]
async fn c4_c6_c7_kitty_http_screen_resource_read_and_subscription()
-> Result<(), Box<dyn std::error::Error>> {
    let port = free_port();
    let server = start_http_server(port, "manual").await;
    let url = format!("http://127.0.0.1:{port}/mcp");
    let client = reqwest::Client::builder().no_proxy().build()?;
    let session = http_init(&client, &url).await?;
    let created = http_tool(
        &client,
        &url,
        &session,
        2,
        "debug_sandbox",
        json!({"action":"create","mode":"clean","ui_backend":"kitty","cols":50,"rows":12}),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let screen_uri = sandbox_screen_uri(&id);
    let initial = http_tool(
        &client,
        &url,
        &session,
        3,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [
                {"type": "keys", "keys": "iKITTY-HTTP<Esc>"},
                {"type": "screen_wait", "condition": "text_present", "text": "KITTY-HTTP", "timeout_ms": 3000}
            ]
        }),
    )
    .await?;
    assert_eq!(initial["data"]["verdict"], json!("pass"), "{initial}");
    sleep(Duration::from_millis(250)).await;
    let first = http_read_resource(&client, &url, &session, 4, &screen_uri)
        .await
        .map_err(|error| format!("kitty screen read failed: {error}"))?;
    assert_eq!(first["backend"], json!("kitty"));
    let frame1 = first["frame_id"].as_str().unwrap().to_string();
    let response = open_sse(&client, &url, &session).await?;
    let (body, collector) = spawn_sse_collector(response);
    http_subscribe(&client, &url, &session, 5, &screen_uri).await?;
    let updated = http_tool(
        &client,
        &url,
        &session,
        6,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [
                {"type": "keys", "keys": "gg0iKITTY-HTTP-NEXT<Esc>"},
                {"type": "screen_wait", "condition": "text_present", "text": "KITTY-HTTP-NEXT", "timeout_ms": 3000}
            ]
        }),
    )
    .await?;
    assert_eq!(updated["data"]["verdict"], json!("pass"), "{updated}");
    assert!(
        wait_body(&body, &screen_uri, Duration::from_secs(3)).await,
        "kitty HTTP screen update missing"
    );
    let changed = http_read_resource(&client, &url, &session, 7, &screen_uri)
        .await
        .map_err(|error| format!("kitty screen reread failed: {error}"))?;
    assert_ne!(changed["frame_id"], json!(frame1));
    http_unsubscribe(&client, &url, &session, 8, &screen_uri).await?;
    collector.abort();
    http_tool(
        &client,
        &url,
        &session,
        9,
        "debug_sandbox",
        json!({"action": "destroy", "experiment_id": id}),
    )
    .await?;
    drop(server);
    Ok(())
}

#[tokio::test]
async fn c4b_c4_eviction_over_budget_pagination_and_fixed_frame_reads()
-> Result<(), Box<dyn std::error::Error>> {
    let (service, _handler) = start_manual_service().await?;
    let big = create_sandbox(&service, "persistent", 500, 200, None).await?;
    let lua = "local s=string.rep('e'..string.char(204,129),500); local lines={}; for i=1,180 do lines[i]=s end; vim.api.nvim_buf_set_lines(0, 0, -1, false, lines); return true";
    let prep = sandbox_call(
        &service,
        json!({
            "action": "run",
            "experiment_id": big,
            "steps": [
                {"type": "lua", "code": lua},
                {"type": "screen", "limit": 1, "max_bytes": 2048}
            ]
        }),
    )
    .await?;
    let frame_id = prep["data"]["run"]["steps"][1]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();
    let screen_uri = sandbox_screen_uri(&big);
    let resource = read_uri_text(&service, &screen_uri).await?;
    assert_eq!(resource["frame_id"], json!(frame_id));
    assert_eq!(resource["truncated"], json!(true));
    assert!(resource["next_cursor"].as_u64().is_some());
    let expected_line = "e\u{301}".repeat(500);
    let resource_lines = resource["lines"].as_array().unwrap();
    assert!(!resource_lines.is_empty());
    assert_eq!(resource_lines[0], json!(expected_line));
    assert!(resource_lines.len() < 180);

    // Paginate the fixed frame while the current screen refreshes; the
    // concatenated pages must equal the original frame.
    let mut collected = Vec::new();
    let mut cursor = 0u64;
    let mut first_page = true;
    loop {
        let mut steps = vec![json!({
            "type": "screen",
            "frame_id": frame_id,
            "cursor": cursor,
            "limit": 40,
            "max_bytes": 48000
        })];
        if first_page {
            steps.push(json!({
                "type": "lua",
                "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'MUTATED'}); return true"
            }));
            first_page = false;
        }
        let report = sandbox_call(
            &service,
            json!({
                "action": "run",
                "experiment_id": big,
                "steps": steps
            }),
        )
        .await?;
        let page = &report["data"]["run"]["steps"][0]["result"];
        assert_eq!(page["frame_id"], json!(frame_id));
        collected.extend(
            page["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|line| line.as_str().unwrap().to_string()),
        );
        if let Some(next) = page["page"]["next_cursor"].as_u64() {
            cursor = next;
        } else {
            break;
        }
    }
    assert_eq!(collected.len(), 200);
    assert!(
        collected[..180].iter().all(|line| line == &expected_line),
        "text rows changed"
    );
    assert!(
        collected[180..].iter().all(|line| line != &expected_line),
        "unexpected extra text rows"
    );
    // The current screen moved on, while the fixed frame URI stays original.
    let current = read_uri_text(&service, &screen_uri).await?;
    assert_ne!(current["frame_id"], json!(frame_id));
    let fixed = read_uri_text(&service, &sandbox_frame_uri(&big, &frame_id)).await?;
    assert_eq!(fixed["frame_id"], json!(frame_id));
    assert_eq!(fixed["lines"][0], json!(expected_line));
    let _ = sandbox_call(&service, json!({"action": "destroy", "experiment_id": big})).await?;

    // C4 eviction: generate more than 32 frames and verify the oldest fixed
    // frame is rejected explicitly.
    let small = create_sandbox(&service, "persistent", 20, 6, None).await?;
    let mut steps = Vec::new();
    for index in 0..34 {
        steps.push(json!({
            "type": "lua",
            "code": format!("vim.api.nvim_buf_set_lines(0, 0, -1, false, {{'frame-{index}'}}); return true")
        }));
        steps.push(json!({"type": "screen", "limit": 1, "max_bytes": 512}));
    }
    let report = sandbox_call(
        &service,
        json!({"action": "run", "experiment_id": small, "steps": steps}),
    )
    .await?;
    let first_frame = report["data"]["run"]["steps"][1]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();
    let error = read_uri_text(&service, &sandbox_frame_uri(&small, &first_frame))
        .await
        .expect_err("evicted frame must fail");
    assert!(
        error.contains("frame_evicted") || error.contains("evicted"),
        "{error}"
    );
    assert!(
        read_uri_text(&service, &sandbox_screen_uri(&small))
            .await
            .is_ok()
    );
    let _ = sandbox_call(
        &service,
        json!({"action": "destroy", "experiment_id": small}),
    )
    .await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn c5_c7_c8_http_and_stdio_session_isolation_and_slow_client()
-> Result<(), Box<dyn std::error::Error>> {
    // Two stdio processes cannot read, subscribe or cancel each other's
    // sandbox screen resources.
    let (service1, _h1) = start_manual_service().await?;
    let (service2, _h2) = start_manual_service().await?;
    let id1 = create_sandbox(&service1, "persistent", 20, 4, None).await?;
    let uri1 = sandbox_screen_uri(&id1);
    assert!(read_uri_text(&service2, &uri1).await.is_err());
    assert!(
        service2
            .subscribe(SubscribeRequestParams {
                meta: None,
                uri: uri1.clone(),
            })
            .await
            .is_err()
    );
    let _ = service2
        .unsubscribe(UnsubscribeRequestParams {
            meta: None,
            uri: uri1.clone(),
        })
        .await;
    assert!(read_uri_text(&service1, &uri1).await.is_ok());
    service1.cancel().await?;
    service2.cancel().await?;

    // Two HTTP sessions: guessing experiment/frame IDs never crosses sessions,
    // and another session's unsubscribe cannot cancel the owner's listener.
    let port = free_port();
    let server = start_http_server(port, "manual").await;
    let url = format!("http://127.0.0.1:{port}/mcp");
    let client = reqwest::Client::builder().no_proxy().build()?;
    let session_a = http_init(&client, &url).await?;
    let session_b = http_init(&client, &url).await?;
    let created = http_tool(
        &client,
        &url,
        &session_a,
        2,
        "debug_sandbox",
        json!({"action":"create","mode":"clean","ui_backend":"persistent","cols":30,"rows":8}),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let uri = sandbox_screen_uri(&id);
    let resources_b = http_list_resources(&client, &url, &session_b, 3)
        .await
        .map_err(|error| format!("list resources failed: {error}"))?;
    assert!(
        !resources_b
            .iter()
            .any(|resource| resource["uri"] == json!(uri)),
        "session B listed session A sandbox: {resources_b:?}"
    );
    assert!(
        http_read_resource(&client, &url, &session_b, 4, &uri)
            .await
            .is_err()
    );
    let value = http_read_resource(&client, &url, &session_a, 5, &uri)
        .await
        .map_err(|error| format!("session A read failed: {error}"))?;
    assert_eq!(value["backend"], json!("persistent"));
    assert!(
        http_subscribe_attempt(&client, &url, &session_b, 6, &uri)
            .await
            .is_err()
    );

    let response = open_sse(&client, &url, &session_a).await?;
    let (body_a, collector) = spawn_sse_collector(response);
    http_subscribe(&client, &url, &session_a, 7, &uri).await?;
    // Session B cannot cancel session A's listener by guessing its URI.
    http_unsubscribe(&client, &url, &session_b, 8, &uri).await?;
    http_tool(
        &client,
        &url,
        &session_a,
        9,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id,
            "steps": [{"type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'HTTP-CHANGE'}); return true"}]
        }),
    )
    .await?;
    assert!(
        wait_body(&body_a, &uri, Duration::from_secs(2)).await,
        "session A lost its subscription after session B unsubscribe"
    );
    assert!(
        http_read_resource(&client, &url, &session_b, 10, &uri)
            .await
            .is_err()
    );
    collector.abort();

    // C8: slow SSE consumer for a PTY screen subscription does not block
    // another reader from observing or inputting; unsubscribe stops it.
    let session_c = http_init(&client, &url).await?;
    let pty_created = http_tool(
        &client,
        &url,
        &session_c,
        11,
        "debug_sandbox",
        json!({"action":"create","mode":"clean","ui_backend":"pty","cols":40,"rows":12}),
    )
    .await?;
    let pty_id = pty_created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pty_uri = sandbox_screen_uri(&pty_id);
    let slow_stream = open_sse(&client, &url, &session_c).await?;
    http_subscribe(&client, &url, &session_c, 12, &pty_uri).await?;
    http_tool(
        &client,
        &url,
        &session_c,
        13,
        "debug_sandbox",
        json!({"action":"input","experiment_id":pty_id,"keys":"iSLOW<Esc>"}),
    )
    .await?;
    // Pause consuming the SSE stream for 5 seconds.
    sleep(Duration::from_secs(5)).await;
    let observed = http_tool(
        &client,
        &url,
        &session_c,
        14,
        "debug_sandbox",
        json!({"action":"observe_terminal","experiment_id":pty_id}),
    )
    .await?;
    assert_eq!(observed["data"]["source"], json!("pty"));
    assert!(
        observed["data"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("SLOW"),
        "{observed}"
    );
    let input2 = http_tool(
        &client,
        &url,
        &session_c,
        15,
        "debug_sandbox",
        json!({"action":"input","experiment_id":pty_id,"keys":"iMORE<Esc>"}),
    )
    .await?;
    assert_eq!(input2["data"]["accepted"], json!(true));
    http_unsubscribe(&client, &url, &session_c, 16, &pty_uri).await?;
    drop(slow_stream);
    http_tool(
        &client,
        &url,
        &session_c,
        17,
        "debug_sandbox",
        json!({"action":"destroy","experiment_id":pty_id}),
    )
    .await?;
    let _ = http_tool(
        &client,
        &url,
        &session_a,
        18,
        "debug_sandbox",
        json!({"action":"destroy","experiment_id":id}),
    )
    .await;
    drop(server);
    Ok(())
}
