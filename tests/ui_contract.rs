//! Phase 3 structured tool contract checks (C1-C3) over stdio and HTTP.

use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

struct WorkNvim {
    child: std::process::Child,
    socket: String,
    _dir: tempfile::TempDir,
}

impl Drop for WorkNvim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_work_nvim(with_plugin: bool) -> Result<WorkNvim, Box<dyn std::error::Error>> {
    let dir = tempfile::Builder::new()
        .prefix("nvim-mcp-contract-")
        .tempdir()?;
    let socket = dir.path().join("work.sock");
    let socket_text = socket.display().to_string();
    let mut args = vec![
        "--headless",
        "-n",
        "-i",
        "NONE",
        "-u",
        "NONE",
        "--listen",
        socket_text.as_str(),
    ];
    let rtp;
    if with_plugin {
        let repo = env!("CARGO_MANIFEST_DIR");
        rtp = format!("lua vim.opt.rtp:append('{repo}')");
        args.push("--cmd");
        args.push(&rtp);
    }
    let child = std::process::Command::new("nvim")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            return Err("work nvim did not listen".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(WorkNvim {
        child,
        socket: socket_text,
        _dir: dir,
    })
}

struct StdioClient {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next_id: u64,
}

impl StdioClient {
    async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let mut child = tokio::process::Command::new(BIN)
            .args(["--connect", "manual"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let mut client = Self {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 1,
        };
        let _ = client
            .rpc(
                "initialize",
                json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "contract-test", "version": "1"}
                }),
            )
            .await
            .map_err(|error| format!("initialize failed: {error}"))?;
        client
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok(client)
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let message = json!({"jsonrpc":"2.0","method":method,"params":params});
        self.stdin
            .write_all(format!("{message}\n").as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        let _ = self.stdin.flush().await;
        Ok(())
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        if let Err(error) = self
            .stdin
            .write_all(format!("{message}\n").as_bytes())
            .await
        {
            return Err(json!({"error_type":"transport_closed","message":error.to_string()}));
        }
        let _ = self.stdin.flush().await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(json!({"error_type":"timeout","message":"response timeout"}));
            }
            let line = match tokio::time::timeout(remaining, self.lines.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => {
                    return Err(json!({"error_type":"transport_closed","message":"server closed"}));
                }
                Ok(Err(error)) => {
                    return Err(
                        json!({"error_type":"transport_error","message":error.to_string()}),
                    );
                }
                Err(_) => return Err(json!({"error_type":"timeout","message":"response timeout"})),
            };
            let value: Value = match serde_json::from_str(&line) {
                Ok(value) => value,
                Err(_) => continue,
            };
            if value.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(error.clone());
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    async fn close(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.kill()).await;
        let _ = self.child.wait().await;
    }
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

struct HttpClient {
    client: reqwest::Client,
    url: String,
    session_id: String,
    next_id: u64,
}

impl HttpClient {
    async fn init(
        client: reqwest::Client,
        url: String,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(
                json!({
                    "jsonrpc":"2.0","id":1,"method":"initialize",
                    "params":{
                        "protocolVersion":"2025-03-26",
                        "capabilities":{},
                        "clientInfo":{"name":"contract-http","version":"1"}
                    }
                })
                .to_string(),
            )
            .send()
            .await?;
        assert_eq!(response.status(), 200);
        let session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .expect("session id")
            .to_string();
        let _ = response.text().await?;
        let response = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", &session_id)
            .body(json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string())
            .send()
            .await?;
        assert_eq!(response.status(), 202);
        Ok(Self {
            client,
            url,
            session_id,
            next_id: 2,
        })
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        let id = self.next_id;
        self.next_id += 1;
        let response = self
            .client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", &self.session_id)
            .body(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string())
            .send()
            .await
            .map_err(|error| json!({"error_type":"transport_error","message":error.to_string()}))?;
        if response.status() != 200 {
            return Err(json!({
                "error_type": "http_status",
                "status": response.status().as_u16()
            }));
        }
        let body = response
            .text()
            .await
            .map_err(|error| json!({"error_type":"transport_error","message":error.to_string()}))?;
        let rpc = extract_rpc_json(&body).ok_or_else(
            || json!({"error_type":"invalid_response","message":format!("bad RPC body: {body}")}),
        )?;
        if let Some(error) = rpc.get("error") {
            return Err(error.clone());
        }
        Ok(rpc.get("result").cloned().unwrap_or(Value::Null))
    }
}

#[allow(clippy::large_enum_variant)]
enum Transport {
    Stdio(StdioClient),
    Http(HttpClient),
}

impl Transport {
    async fn call(&mut self, name: &str, arguments: Value) -> Result<Value, Value> {
        let params = json!({"name": name, "arguments": arguments});
        match self {
            Transport::Stdio(client) => client.rpc("tools/call", params).await,
            Transport::Http(client) => client.rpc("tools/call", params).await,
        }
    }

    async fn list_tools(&mut self) -> Result<Vec<Value>, Value> {
        let result = match self {
            Transport::Stdio(client) => client.rpc("tools/list", json!({})).await?,
            Transport::Http(client) => client.rpc("tools/list", json!({})).await?,
        };
        Ok(result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    async fn close(self) {
        if let Transport::Stdio(client) = self {
            client.close().await;
        }
    }
}

fn tool_payload(result: &Value) -> Value {
    let text = result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("");
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
}

fn assert_structured_result(result: &Value, schema: &Value, label: &str) -> Value {
    assert_ne!(
        result.get("isError").and_then(Value::as_bool),
        Some(true),
        "{label}: unexpected isError=true result: {result}"
    );
    let structured = result
        .get("structuredContent")
        .unwrap_or_else(|| panic!("{label}: missing structuredContent: {result}"));
    assert!(
        structured.is_object(),
        "{label}: structuredContent must be an object: {structured}"
    );
    let text = result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{label}: missing JSON text content: {result}"));
    let parsed: Value = serde_json::from_str(text)
        .unwrap_or_else(|error| panic!("{label}: text content is not JSON: {error}: {text}"));
    assert_eq!(
        &parsed, structured,
        "{label}: text JSON and structuredContent differ"
    );
    let validator = jsonschema::validator_for(schema)
        .unwrap_or_else(|error| panic!("{label}: invalid outputSchema: {error}"));
    assert!(
        validator.is_valid(structured),
        "{label}: structuredContent does not validate against outputSchema: {structured}"
    );
    structured.clone()
}

fn assert_image_structured_result(result: &Value, schema: &Value, label: &str) -> Value {
    let structured = assert_structured_result(result, schema, label);
    let content = result["content"].as_array().expect("content array");
    assert_eq!(
        content.len(),
        2,
        "{label}: expected JSON text + image blocks"
    );
    assert_eq!(content[0]["type"], json!("text"));
    assert_eq!(content[1]["type"], json!("image"));
    assert_eq!(content[1]["mimeType"], json!("image/png"));
    let image_data = content[1]["data"].as_str().expect("image base64");
    assert!(image_data.len() > 100);
    assert!(
        !structured.to_string().contains(image_data),
        "{label}: structured content must contain metadata only, not image bytes"
    );
    structured
}

macro_rules! ok_structured {
    ($transport:expr, $schemas:expr, $name:expr, $args:expr) => {{
        let name = $name;
        let result = $transport
            .call(name, $args)
            .await
            .unwrap_or_else(|error| panic!("{name} failed: {error}"));
        let schema = $schemas
            .get(name)
            .unwrap_or_else(|| panic!("{name} lacks outputSchema"));
        assert_structured_result(&result, schema, name)
    }};
}

async fn exercise_contract(
    transport: &mut Transport,
    work_socket: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    // Connect a working instance first so the optional connection-aware
    // debug_ui tool is listed.
    let connected = transport
        .call("connect", json!({"target": work_socket}))
        .await
        .expect("connect working nvim");
    let connection_id = tool_payload(&connected)["connection_id"]
        .as_str()
        .expect("connection_id")
        .to_string();

    let tools = transport.list_tools().await.expect("tools/list");
    let mut schemas = std::collections::HashMap::new();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap_or("");
        if matches!(name, "debug_sandbox" | "debug_reproduce_issue" | "debug_ui") {
            let schema = tool
                .get("outputSchema")
                .unwrap_or_else(|| panic!("{name} lacks outputSchema: {tool}"));
            assert_eq!(schema["type"], json!("object"), "{name} schema root");
            schemas.insert(name.to_string(), schema.clone());
        }
    }
    for required in ["debug_sandbox", "debug_reproduce_issue", "debug_ui"] {
        assert!(schemas.contains_key(required), "missing tool {required}");
    }

    // C1: enumerate every debug_sandbox action/call form and validate each
    // successful response against the declared schema.
    let plan = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "plan", "mode": "clean"})
    );
    assert_eq!(plan["data"]["plan"]["ui_backend"], json!("temporary"));

    let created = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "create", "mode": "clean", "ui_backend": "persistent", "cols": 30, "rows": 8})
    );
    let id1 = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let created2 = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "create", "mode": "clean", "ui_backend": "persistent", "cols": 30, "rows": 8})
    );
    let id2 = created2["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let created_pty = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "create", "mode": "clean", "ui_backend": "pty", "cols": 40, "rows": 12})
    );
    let id_pty = created_pty["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let list = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "list"})
    );
    assert_eq!(list["data"]["experiments"].as_array().unwrap().len(), 3);

    ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "reload", "experiment_id": id1})
    );
    let run_ok = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id1,
            "steps": [
                {"type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'CONTRACT-OK'}); return true"},
                {"type": "screen"},
                {"type": "screen_assert", "text": "CONTRACT-OK"}
            ]
        })
    );
    assert_eq!(run_ok["data"]["verdict"], json!("pass"));

    let run_fail = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id1,
            "steps": [{"type": "screen_assert", "text": "MISSING"}]
        })
    );
    assert_eq!(run_fail["data"]["verdict"], json!("fail"));
    assert_eq!(
        run_fail["data"]["run"]["steps"][0]["result"]["error_type"],
        json!("screen_assertion_failed")
    );

    let run_error = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id1,
            "steps": [{"type": "lua", "code": "error('boom')"}]
        })
    );
    assert_eq!(run_error["data"]["verdict"], json!("invalid"));
    assert_eq!(
        run_error["data"]["run"]["steps"][0]["result"]["error_type"],
        json!("step_error")
    );

    let run_timeout = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id1,
            "steps": [{"type": "screen_wait", "condition": "text_present", "text": "NEVER", "timeout_ms": 60}]
        })
    );
    assert_eq!(run_timeout["data"]["verdict"], json!("invalid"));
    assert_eq!(
        run_timeout["data"]["run"]["steps"][0]["status"],
        json!("timeout")
    );
    assert_eq!(
        run_timeout["data"]["run"]["steps"][0]["result"]["error_type"],
        json!("wait_timeout")
    );

    let compare = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({
            "action": "compare",
            "experiment_id": id1,
            "other_experiment_id": id2,
            "steps": [{"type": "lua", "code": "return 1"}]
        })
    );
    assert_eq!(compare["data"]["agree"], json!(true));

    let observed = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "observe_terminal", "experiment_id": id_pty})
    );
    assert_eq!(observed["data"]["source"], json!("pty"));
    let captured = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "capture", "experiment_id": id_pty})
    );
    let image_id = captured["data"]["image_id"]
        .as_str()
        .expect("image_id")
        .to_string();
    let image_result = transport
        .call(
            "debug_sandbox",
            json!({"action": "read_image", "image_id": image_id}),
        )
        .await
        .expect("read_image");
    assert_image_structured_result(
        &image_result,
        schemas.get("debug_sandbox").unwrap(),
        "debug_sandbox read_image",
    );
    ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "recover", "experiment_id": id_pty, "control_key": "enter"})
    );
    ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "resize", "experiment_id": id_pty, "cols": 40, "rows": 12})
    );
    ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({"action": "input", "experiment_id": id_pty, "keys": "iCONTRACT<Esc>"})
    );

    // Unsupported capability inside a run is reported as structured business
    // failure, while action-level capability refusal stays a JSON-RPC error.
    let pty_unsupported = ok_structured!(
        transport,
        schemas,
        "debug_sandbox",
        json!({
            "action": "run",
            "experiment_id": id_pty,
            "steps": [{"type": "screen_assert", "float_path": "floats", "count": 1}]
        })
    );
    assert_eq!(
        pty_unsupported["data"]["run"]["steps"][0]["result"]["error_type"],
        json!("unsupported_capability")
    );

    let repro = ok_structured!(
        transport,
        schemas,
        "debug_reproduce_issue",
        json!({
            "experiment_id": id1,
            "steps": [{"type": "lua", "code": "return 1"}],
            "snapshot_sections": []
        })
    );
    assert_eq!(repro["data"]["verdict"], json!("pass"));

    // C2: protocol-level validation and capability errors remain JSON-RPC
    // errors with stable error_type data and no fake structured success.
    let invalid = transport
        .call(
            "debug_sandbox",
            json!({"action": "plan", "mode": "clean", "cols": 0}),
        )
        .await
        .expect_err("invalid dimensions must fail");
    assert!(invalid.get("result").is_none(), "{invalid}");
    assert_eq!(
        invalid["data"]["error_type"],
        json!("invalid_params"),
        "{invalid}"
    );
    let unsupported = transport
        .call(
            "debug_sandbox",
            json!({"action": "observe_terminal", "experiment_id": id1}),
        )
        .await
        .expect_err("observe_terminal on persistent must fail");
    assert_eq!(
        unsupported["data"]["error_type"],
        json!("unsupported_capability"),
        "{unsupported}"
    );

    // C1: enumerate every debug_ui action and validate success responses.
    let setup = transport
        .call(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "vim.g.nvim_mcp_ui_auto_decision = 'allow'; vim.api.nvim_buf_set_lines(0, 0, -1, false, {'TARGET'}); return true"
            }),
        )
        .await
        .expect("exec_lua setup");
    let _ = tool_payload(&setup);
    let request = ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({
            "action": "request",
            "connection_id": connection_id,
            "permissions": ["observe", "input"]
        })
    );
    let handle = request["data"]["handle_id"]
        .as_str()
        .expect("handle_id")
        .to_string();
    ok_structured!(transport, schemas, "debug_ui", json!({"action": "list"}));
    ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({"action": "attach", "handle_id": handle})
    );
    let observed = ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({"action": "observe", "handle_id": handle})
    );
    let frame_id = observed["data"]["frame_id"]
        .as_str()
        .expect("live frame_id")
        .to_string();
    ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({
            "action": "wait",
            "handle_id": handle,
            "condition": "text_present",
            "text": "TARGET",
            "timeout_ms": 1000
        })
    );
    ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({"action": "diff", "handle_id": handle, "base": frame_id})
    );
    ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({"action": "assert", "handle_id": handle, "frame_id": frame_id, "text": "TARGET"})
    );
    ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({"action": "input", "handle_id": handle, "keys": "iX<Esc>"})
    );
    ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({"action": "detach", "handle_id": handle})
    );
    let request2 = ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({
            "action": "request",
            "connection_id": connection_id,
            "permissions": ["observe"]
        })
    );
    let handle2 = request2["data"]["handle_id"]
        .as_str()
        .expect("handle2")
        .to_string();
    ok_structured!(
        transport,
        schemas,
        "debug_ui",
        json!({"action": "revoke", "handle_id": handle2})
    );

    // C2/C3: authorization failures are protocol errors with stable fields,
    // and do not leak screen content.
    let denied = transport
        .call(
            "debug_ui",
            json!({"action": "observe", "handle_id": handle}),
        )
        .await
        .expect_err("detached handle must fail");
    assert!(
        denied["data"]["error_type"].is_string(),
        "authorization error lacks error_type: {denied}"
    );
    assert!(
        !denied.to_string().contains("TARGET"),
        "authorization failure leaked screen content: {denied}"
    );

    for (action, id) in [("destroy", id_pty), ("destroy", id2), ("destroy", id1)] {
        ok_structured!(
            transport,
            schemas,
            "debug_sandbox",
            json!({"action": action, "experiment_id": id})
        );
    }
    Ok(())
}

async fn start_http_server(port: u16) -> Result<tokio::process::Child, Box<dyn std::error::Error>> {
    let child = tokio::process::Command::new(BIN)
        .args([
            "--http-port",
            &port.to_string(),
            "--http-host",
            "127.0.0.1",
            "--connect",
            "manual",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return Ok(child);
        }
        if started.elapsed() > Duration::from_secs(10) {
            return Err("http server did not listen".into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn c1_c2_c3_structured_contract_over_stdio() -> Result<(), Box<dyn std::error::Error>> {
    let work = start_work_nvim(true)?;
    let mut transport = Transport::Stdio(StdioClient::start().await?);
    exercise_contract(&mut transport, &work.socket).await?;
    transport.close().await;
    Ok(())
}

#[tokio::test]
async fn c1_c2_c3_structured_contract_over_http() -> Result<(), Box<dyn std::error::Error>> {
    let work = start_work_nvim(true)?;
    let port = free_port();
    let mut server = start_http_server(port).await?;
    let url = format!("http://127.0.0.1:{port}/mcp");
    let client = reqwest::Client::builder().no_proxy().build()?;
    let http = HttpClient::init(client, url).await?;
    let mut transport = Transport::Http(http);
    let outcome = exercise_contract(&mut transport, &work.socket).await;
    transport.close().await;
    let _ = server.kill().await;
    let _ = server.wait().await;
    outcome
}
