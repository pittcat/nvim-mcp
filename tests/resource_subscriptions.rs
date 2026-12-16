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
        assert_eq!(value["resource_kind"].is_string(), true, "{value}");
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
        loop {
            match tokio::time::timeout(Duration::from_secs(10), stream.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    captured
                        .lock()
                        .unwrap()
                        .push_str(&String::from_utf8_lossy(&chunk));
                }
                _ => break,
            }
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
