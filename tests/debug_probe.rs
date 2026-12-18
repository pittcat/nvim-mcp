//! U2 feasibility probes (P01–P06).
//! P01/P02/P06 run the Lua fixture in a disposable Neovim process; P03–P05
//! use the vendored, fixed-commit OSV adapter over a real TCP DAP connection
//! and an independent MCP client for out-of-band verification.

mod common;

use std::collections::{HashMap, VecDeque};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::{McpSession, find_binary};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testdata/debug/runtime/probe.lua"
);
const OSV_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/testdata/debug/osv");

fn fixture_marker_line(marker: &str) -> usize {
    let contents = std::fs::read_to_string(FIXTURE).expect("read fixture");
    let needle = format!("probe-hit:{marker}");
    contents
        .lines()
        .position(|line| line.contains(&needle))
        .map(|index| index + 1)
        .unwrap_or_else(|| panic!("fixture marker {marker} missing"))
}

fn lua_quote(path: &str) -> String {
    path.replace('\\', "\\\\").replace('\'', "\\'")
}

async fn run_probe_suite() -> Result<Value, String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let mut command = tokio::process::Command::new(find_binary("nvim"));
    command
        .kill_on_drop(true)
        .current_dir(dir.path())
        .args(["--headless", "--clean", "-u", "NONE", "-l", FIXTURE])
        .env("NVIM_MCP_PROBE_MODE", "suite")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .map_err(|_| "probe suite timed out".to_string())?
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "probe suite failed: {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| format!("probe suite printed no JSON: {stdout}"))?;
    serde_json::from_str(line).map_err(|error| format!("invalid probe JSON: {error}; {stdout}"))
}

#[tokio::test]
async fn p01_p02_p06_luajit_hook_feasibility() -> Result<(), Box<dyn std::error::Error>> {
    let results = run_probe_suite().await.map_err(std::io::Error::other)?;
    let env = &results["environment"];
    assert!(env["nvim"].as_str().is_some_and(|v| !v.is_empty()), "{env}");
    assert_eq!(env["lua"], json!("Lua 5.1"), "{env}");
    assert!(
        env["luajit"]
            .as_str()
            .is_some_and(|v| v.starts_with("LuaJIT")),
        "{env}"
    );

    // P01: sync, delayed load, scheduled callback, coroutine, tail call.
    let p01 = &results["p01"];
    assert_eq!(p01["sync"]["result"], json!("width=7"), "{p01}");
    assert_eq!(p01["sync"]["zero_result"], Value::Null, "{p01}");
    assert_eq!(
        p01["sync"]["expected_line"],
        json!(fixture_marker_line("sync"))
    );
    assert!(
        p01["sync"]["marker_hits"].as_u64().unwrap_or(0) >= 1,
        "{p01}"
    );
    assert_eq!(p01["sync"]["locals"]["width"]["kind"], json!("number"));
    assert_eq!(p01["sync"]["locals"]["width"]["value"], json!(7));
    let sync_frame = &p01["sync"]["frames"][0];
    assert_eq!(sync_frame["name"], json!("sync_function"), "{p01}");
    assert_eq!(sync_frame["what"], json!("Lua"), "{p01}");
    assert!(
        sync_frame["source"]
            .as_str()
            .unwrap_or_default()
            .ends_with("probe.lua")
    );

    assert_eq!(p01["delayed"]["result"], json!(3), "{p01}");
    assert_eq!(p01["delayed"]["source"], json!("@probe-delayed.lua"));
    let delayed_lines = p01["delayed"]["lines"].as_array().expect("delayed lines");
    assert!(
        delayed_lines.iter().any(|line| line == &json!(4)),
        "delayed load must hit the loop body line: {p01}"
    );

    assert_eq!(p01["scheduled"]["done"], json!(true), "{p01}");
    assert_eq!(
        p01["scheduled"]["expected_line"],
        json!(fixture_marker_line("scheduled"))
    );
    assert!(
        p01["scheduled"]["marker_hits"].as_u64().unwrap_or(0) >= 1,
        "{p01}"
    );

    assert_eq!(p01["coroutine"]["ok"], json!(true), "{p01}");
    assert_eq!(p01["coroutine"]["value"], json!(7));
    assert_eq!(
        p01["coroutine"]["expected_line"],
        json!(fixture_marker_line("coroutine"))
    );
    assert!(
        p01["coroutine"]["explicit_hits"].as_u64().unwrap_or(0) >= 1,
        "{p01}"
    );
    assert!(
        p01["coroutine"]["inherited_hits"].as_u64().unwrap_or(0) >= 1,
        "{p01}"
    );

    assert_eq!(p01["tail"]["result"], json!(2), "{p01}");
    assert_eq!(
        p01["tail"]["expected_line"],
        json!(fixture_marker_line("tail"))
    );
    assert_eq!(p01["tail"]["locals"]["depth"]["value"], json!(1));
    assert_eq!(
        p01["tail"]["frames"][0]["name"],
        json!("tail_caller"),
        "{p01}"
    );

    // P02: external hook conflict, own install/remove, replacement detection.
    let p02 = &results["p02"];
    assert_eq!(p02["conflict"]["status"], json!("conflict"), "{p02}");
    assert_eq!(p02["conflict"]["installed"], json!(false));
    assert_eq!(p02["conflict"]["function_preserved"], json!(true));
    assert_eq!(p02["conflict"]["mask"]["preserved"], json!(true));
    assert_eq!(p02["conflict"]["count"]["preserved"], json!(true));
    assert_eq!(p02["conflict"]["mask"]["before"], json!("l"));
    assert_eq!(p02["conflict"]["count"]["before"], json!(2));
    assert_eq!(p02["conflict"]["collector_hits"], json!(0));
    assert!(
        p02["conflict"]["external_calls_after"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "{p02}"
    );
    assert_eq!(p02["conflict"]["callback_fired"], json!(true));
    assert_eq!(p02["conflict"]["result"], json!("width=1"));

    assert_eq!(p02["own_install"]["status"], json!("installed"), "{p02}");
    assert!(p02["own_install"]["hits"].as_u64().unwrap_or(0) > 0);
    assert_eq!(p02["own_install"]["remove_status"], json!("removed"));
    assert_eq!(p02["own_install"]["hook_after_remove"], json!("nil"));
    assert_eq!(p02["own_install"]["hits_after_remove"], json!(0));
    assert_eq!(p02["own_install"]["result"], json!("width=2"));
    assert_eq!(p02["own_install"]["after_remove_result"], json!("width=3"));

    assert_eq!(
        p02["replacement"]["remove_status"],
        json!("hook_replaced"),
        "{p02}"
    );
    assert_eq!(p02["replacement"]["removed"], json!(false));
    assert_eq!(p02["replacement"]["hook_preserved"], json!(true));
    assert_eq!(p02["replacement"]["mask"], json!("l"));
    assert_eq!(p02["replacement"]["count"], json!(2));
    assert!(p02["replacement"]["non_own_calls"].as_u64().unwrap_or(0) > 0);
    assert_eq!(p02["replacement"]["non_own_callback_fired"], json!(true));
    assert_eq!(p02["replacement"]["result"], json!("width=4"));

    // P06: same workload, hook off, hot trace (without flush) and flushed hook.
    let p06 = &results["p06"];
    for group in ["off", "on_flush", "on_hot"] {
        assert_eq!(
            p06[group].as_array().map(Vec::len),
            Some(5),
            "expected 5 raw samples for {group}: {p06}"
        );
        for sample in p06[group].as_array().unwrap() {
            assert!(
                sample["wall_ms"].as_f64().unwrap_or(-1.0) >= 0.0,
                "{sample}"
            );
            assert!(sample["cpu_ms"].as_f64().unwrap_or(-1.0) >= 0.0, "{sample}");
        }
    }
    let events = &p06["median_hook_events"];
    assert_eq!(events["off"], json!(0), "{p06}");
    assert!(
        events["on_flush"].as_f64().unwrap_or(0.0) >= 20_000.0,
        "{p06}"
    );
    assert!(
        events["on_hot"].as_f64().unwrap_or(0.0)
            < events["on_flush"].as_f64().unwrap_or(0.0) / 100.0,
        "{p06}"
    );
    assert!(
        p06["median_wall_ms"]["on_flush"].as_f64().unwrap_or(0.0)
            > p06["median_wall_ms"]["off"].as_f64().unwrap_or(0.0),
        "{p06}"
    );

    println!(
        "U2_PROBE_P01_P02_P06 {}",
        serde_json::json!({
            "p01": p01,
            "p02": p02,
            "p06": p06,
        })
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// OSV / DAP harness (P03–P05)
// ---------------------------------------------------------------------------

struct TargetGuard(Child);

impl Drop for TargetGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_target_with_osv(dir: &std::path::Path) -> Result<(TargetGuard, String), String> {
    let socket = dir.join("osv-target.sock");
    let socket_text = socket.display().to_string();
    let rtp = format!("lua vim.opt.rtp:append('{}')", lua_quote(OSV_DIR));
    let child = std::process::Command::new(find_binary("nvim"))
        .args([
            "--headless",
            "--clean",
            "-u",
            "NONE",
            "--listen",
            &socket_text,
            "--cmd",
            &rtp,
        ])
        .env("NVIM_MCP_PROBE_MODE", "library")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let started = Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            let mut guard = TargetGuard(child);
            let _ = guard.0.kill();
            return Err(format!("target did not listen on {socket_text}"));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok((TargetGuard(child), socket_text))
}

fn tool_error_text(value: &Value) -> Option<String> {
    value.get("error").map(|error| {
        error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string())
    })
}

fn parse_tool_response(response: &Value) -> Result<Value, String> {
    if let Some(error) = tool_error_text(response) {
        return Err(error);
    }
    let text = response
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("");
    if text.is_empty() {
        return Ok(response.clone());
    }
    serde_json::from_str(text).or_else(|_| Ok(json!({ "text": text })))
}

async fn exec_lua(
    session: &mut McpSession,
    connection_id: &str,
    code: &str,
) -> Result<Value, String> {
    let response = session
        .call(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "format": "json",
                "code": code,
            }),
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok(response.get("result").cloned().unwrap_or(response))
}

fn free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
    let port = listener
        .local_addr()
        .map_err(|error| error.to_string())?
        .port();
    drop(listener);
    Ok(port)
}

struct DapClient {
    stream: TcpStream,
    next_seq: u64,
    events: VecDeque<Value>,
    responses: HashMap<u64, Value>,
}

impl DapClient {
    fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            next_seq: 1,
            events: VecDeque::new(),
            responses: HashMap::new(),
        }
    }

    async fn send(&mut self, message: &Value) -> Result<(), String> {
        let body = serde_json::to_string(message).map_err(|error| error.to_string())?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        self.stream
            .write_all(header.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        self.stream
            .write_all(body.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        self.stream.flush().await.map_err(|error| error.to_string())
    }

    async fn read_message(&mut self, timeout: Duration) -> Result<Value, String> {
        let read = async {
            let mut header = Vec::new();
            loop {
                let mut byte = [0u8; 1];
                self.stream
                    .read_exact(&mut byte)
                    .await
                    .map_err(|error| error.to_string())?;
                header.push(byte[0]);
                if header.ends_with(b"\r\n\r\n") {
                    break;
                }
                if header.len() > 4096 {
                    return Err("DAP header too large".to_string());
                }
            }
            let header_text = String::from_utf8_lossy(&header).to_string();
            let length = header_text
                .lines()
                .find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .ok_or_else(|| format!("DAP header lacks Content-Length: {header_text}"))?;
            let mut body = vec![0u8; length];
            self.stream
                .read_exact(&mut body)
                .await
                .map_err(|error| error.to_string())?;
            serde_json::from_slice(&body).map_err(|error| error.to_string())
        };
        tokio::time::timeout(timeout, read)
            .await
            .map_err(|_| format!("DAP read timed out after {timeout:?}"))?
    }

    fn dispatch(&mut self, message: Value) -> Value {
        match message.get("type").and_then(Value::as_str) {
            Some("response") => {
                if let Some(request_seq) = message.get("request_seq").and_then(Value::as_u64) {
                    self.responses.insert(request_seq, message.clone());
                }
            }
            Some("event") => self.events.push_back(message.clone()),
            _ => {}
        }
        message
    }

    async fn send_request(&mut self, command: &str, arguments: Value) -> Result<u64, String> {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.send(&json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        }))
        .await?;
        Ok(seq)
    }

    async fn wait_response(&mut self, seq: u64, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(response) = self.responses.remove(&seq) {
                if response.get("success") != Some(&json!(true)) {
                    return Err(format!("DAP request {seq} failed: {response}"));
                }
                return Ok(response);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("DAP response {seq} timed out"));
            }
            let message = self.read_message(left).await?;
            self.dispatch(message);
        }
    }

    async fn wait_event(&mut self, event: &str, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(index) = self
                .events
                .iter()
                .position(|item| item.get("event").and_then(Value::as_str) == Some(event))
            {
                return self
                    .events
                    .remove(index)
                    .ok_or_else(|| "event vanished".to_string());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("DAP event {event} timed out"));
            }
            let message = self.read_message(left).await?;
            self.dispatch(message);
        }
    }

    async fn request(
        &mut self,
        command: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let seq = self.send_request(command, arguments).await?;
        self.wait_response(seq, timeout).await
    }

    async fn stack_top(&mut self, timeout: Duration) -> Result<Value, String> {
        let response = self
            .request("stackTrace", json!({"threadId": 1}), timeout)
            .await?;
        response
            .pointer("/body/stackFrames/0")
            .cloned()
            .ok_or_else(|| format!("stackTrace returned no frames: {response}"))
    }
}

struct OsvHarness {
    _dir: tempfile::TempDir,
    _target: TargetGuard,
    session: McpSession,
    probe_rpc: McpSession,
    probe_rpc_connection: String,
    probe_edit: McpSession,
    probe_edit_connection: String,
    dap: DapClient,
    trigger_id: u64,
    break_line: usize,
}

async fn start_osv_paused() -> Result<OsvHarness, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let (target, socket) = spawn_target_with_osv(dir.path())?;
    let mut session = McpSession::start().await?;
    let connected = session.call("connect", json!({"target": socket})).await?;
    let connection_id = connected["connection_id"]
        .as_str()
        .ok_or("missing connection_id")?
        .to_string();
    let mut probe_rpc = McpSession::start().await?;
    let probe_rpc_connection =
        probe_rpc.call("connect", json!({"target": socket})).await?["connection_id"]
            .as_str()
            .ok_or("missing probe connection")?
            .to_string();
    let mut probe_edit = McpSession::start().await?;
    let probe_edit_connection = probe_edit
        .call("connect", json!({"target": socket}))
        .await?["connection_id"]
        .as_str()
        .ok_or("missing edit connection")?
        .to_string();

    let port = free_port().map_err(std::io::Error::other)?;
    let launch = exec_lua(
        &mut session,
        &connection_id,
        &format!(
            "local ok, osv = pcall(require, 'osv'); if not ok then return {{error = 'osv_missing: ' .. tostring(osv)}} end; local server = osv.launch({{host = '127.0.0.1', port = {port}, output = false, break_on_exception = false}}); if not server then return {{error = 'osv_launch_failed'}} end; return server"
        ),
    )
    .await
    .map_err(std::io::Error::other)?;
    if let Some(error) = launch.get("error").and_then(Value::as_str) {
        return Err(format!("OSV launch failed: {error}").into());
    }

    let mut stream = None;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Ok(candidate) = TcpStream::connect(("127.0.0.1", port)).await {
            stream = Some(candidate);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let stream = stream.ok_or("OSV DAP port did not accept a connection")?;
    let mut dap = DapClient::new(stream);
    let timeout = Duration::from_secs(5);
    let initialize = dap
        .request(
            "initialize",
            json!({
                "adapterID": "nlua",
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "pathFormat": "path"
            }),
            timeout,
        )
        .await?;
    assert_eq!(initialize["success"], json!(true), "{initialize}");
    dap.wait_event("initialized", timeout).await?;

    let break_line = fixture_marker_line("osv-start");
    let _attach_seq = dap.send_request("attach", json!({})).await?;
    let breakpoints = dap
        .request(
            "setBreakpoints",
            json!({
                "source": {"path": FIXTURE},
                "breakpoints": [{"line": break_line}]
            }),
            timeout,
        )
        .await?;
    assert_eq!(
        breakpoints["body"]["breakpoints"][0]["verified"],
        json!(true),
        "{breakpoints}"
    );
    let configured = dap.request("configurationDone", json!({}), timeout).await?;
    assert_eq!(configured["success"], json!(true), "{configured}");

    // Wait until OSV has attached its hook to this target.
    let mut attached = false;
    for _ in 0..60 {
        let value = exec_lua(
            &mut probe_rpc,
            &probe_rpc_connection,
            "return debug.gethook() ~= nil",
        )
        .await
        .map_err(std::io::Error::other)?;
        if value == json!(true) {
            attached = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !attached {
        return Err("OSV did not install its debug hook within 3 seconds".into());
    }

    let trigger_code = format!(
        "local M = dofile('{}'); return M.osv_workflow(3)",
        lua_quote(FIXTURE)
    );
    let trigger_id = session
        .send_call(
            "exec_lua",
            json!({"connection_id": connection_id, "format": "json", "code": trigger_code}),
        )
        .await?;
    let stopped = dap.wait_event("stopped", timeout).await?;
    assert_eq!(stopped["body"]["reason"], json!("breakpoint"), "{stopped}");

    Ok(OsvHarness {
        _dir: dir,
        _target: target,
        session,
        probe_rpc,
        probe_rpc_connection,
        probe_edit,
        probe_edit_connection,
        dap,
        trigger_id,
        break_line,
    })
}

fn variables_map(response: &Value) -> Value {
    let mut map = serde_json::Map::new();
    if let Some(items) = response
        .pointer("/body/variables")
        .and_then(Value::as_array)
    {
        for item in items {
            if let (Some(name), Some(value)) = (
                item.get("name").and_then(Value::as_str),
                item.get("value").and_then(Value::as_str),
            ) {
                map.insert(name.to_string(), json!(value));
            }
        }
    }
    Value::Object(map)
}

#[tokio::test]
async fn p03_osv_attach_breakpoint_stack_steps_and_disconnect()
-> Result<(), Box<dyn std::error::Error>> {
    let mut h = start_osv_paused().await?;
    let timeout = Duration::from_secs(5);

    let initial_frame = h.dap.stack_top(timeout).await?;
    assert_eq!(
        initial_frame["line"],
        json!(h.break_line),
        "{initial_frame}"
    );
    let initial_source = initial_frame
        .pointer("/source/path")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        std::fs::canonicalize(initial_source).ok() == std::fs::canonicalize(FIXTURE).ok(),
        "OSV source path {initial_source} must resolve to the fixture"
    );

    let scopes = h
        .dap
        .request("scopes", json!({"frameId": initial_frame["id"]}), timeout)
        .await?;
    let variables_reference = scopes
        .pointer("/body/scopes/0/variablesReference")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("scopes missing variablesReference: {scopes}"))?;
    let variables = h
        .dap
        .request(
            "variables",
            json!({"variablesReference": variables_reference}),
            timeout,
        )
        .await?;
    let locals = variables_map(&variables);
    assert_eq!(locals["width"], json!("3"), "{locals}");

    // next -> osv-call line
    h.dap
        .request("next", json!({"threadId": 1}), timeout)
        .await?;
    let step = h.dap.wait_event("stopped", timeout).await?;
    let after_next = h.dap.stack_top(timeout).await?;
    assert_eq!(step["body"]["reason"], json!("step"), "{step}");
    assert_eq!(
        after_next["line"],
        json!(fixture_marker_line("osv-call")),
        "{after_next}"
    );

    // stepIn -> leaf line
    h.dap
        .request("stepIn", json!({"threadId": 1}), timeout)
        .await?;
    let step = h.dap.wait_event("stopped", timeout).await?;
    assert_eq!(step["body"]["reason"], json!("step"), "{step}");
    let after_in = h.dap.stack_top(timeout).await?;
    assert_eq!(
        after_in["line"],
        json!(fixture_marker_line("osv-leaf")),
        "{after_in}"
    );

    // stepOut -> after line
    h.dap
        .request("stepOut", json!({"threadId": 1}), timeout)
        .await?;
    let step = h.dap.wait_event("stopped", timeout).await?;
    assert_eq!(step["body"]["reason"], json!("step"), "{step}");
    let after_out = h.dap.stack_top(timeout).await?;
    assert_eq!(
        after_out["line"],
        json!(fixture_marker_line("osv-after")),
        "{after_out}"
    );

    // continue -> trigger finishes with the workflow result
    h.dap
        .request("continue", json!({"threadId": 1}), timeout)
        .await?;
    let responses = tokio::time::timeout(
        Duration::from_secs(5),
        h.session.read_responses(&[h.trigger_id]),
    )
    .await??;
    let trigger = parse_tool_response(
        responses
            .get(&h.trigger_id)
            .ok_or("trigger response missing")?,
    )?;
    assert_eq!(trigger["result"], json!("done:6"), "{trigger}");

    // graceful disconnect restores the hook state and keeps the target usable.
    let disconnect = h.dap.request("disconnect", json!({}), timeout).await?;
    assert_eq!(disconnect["success"], json!(true), "{disconnect}");
    drop(h.dap);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = exec_lua(
        &mut h.probe_edit,
        &h.probe_edit_connection,
        "local hook = debug.gethook(); vim.api.nvim_buf_set_lines(0, 0, -1, false, {'AFTER-DISCONNECT'}); return { line = vim.api.nvim_buf_get_lines(0, 0, 1, false)[1], hook = hook == nil and 'none' or 'present' }",
    )
    .await
    .map_err(std::io::Error::other)?;
    assert_eq!(after["line"], json!("AFTER-DISCONNECT"), "{after}");

    println!(
        "U2_PROBE_P03 {}",
        json!({
            "breakpoint_line": h.break_line,
            "source_path": initial_source,
            "locals": locals,
            "next_line": after_next["line"],
            "stepIn_line": after_in["line"],
            "stepOut_line": after_out["line"],
            "trigger_result": trigger["result"],
            "hook_after_disconnect": after["hook"],
            "disconnect_success": disconnect["success"],
        })
    );
    Ok(())
}

#[tokio::test]
async fn p04_parallel_rpc_dap_and_edit_probes_while_paused()
-> Result<(), Box<dyn std::error::Error>> {
    let mut h = start_osv_paused().await?;
    let probe_timeout = Duration::from_secs(2);
    let rpc_conn = h.probe_rpc_connection.clone();
    let edit_conn = h.probe_edit_connection.clone();
    let rpc = &mut h.probe_rpc;
    let edit = &mut h.probe_edit;
    let dap = &mut h.dap;

    let started = Instant::now();
    let rpc_probe = async {
        let begin = Instant::now();
        let result = tokio::time::timeout(
            probe_timeout,
            rpc.call(
                "exec_lua",
                json!({"connection_id": rpc_conn, "format": "json", "code": "return 1 + 1"}),
            ),
        )
        .await;
        let elapsed = begin.elapsed();
        (
            elapsed.as_millis() as u64,
            elapsed.as_micros() as u64,
            result,
        )
    };
    let edit_probe = async {
        let begin = Instant::now();
        let result = tokio::time::timeout(
            probe_timeout,
            edit.call(
                "exec_lua",
                json!({
                    "connection_id": edit_conn,
                    "format": "json",
                    "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'PAUSED-EDIT'}); return vim.api.nvim_buf_get_lines(0, 0, 1, false)[1]"
                }),
            ),
        )
        .await;
        let elapsed = begin.elapsed();
        (
            elapsed.as_millis() as u64,
            elapsed.as_micros() as u64,
            result,
        )
    };
    let dap_probe = async {
        let begin = Instant::now();
        let result = dap.request("threads", json!({}), probe_timeout).await;
        let elapsed = begin.elapsed();
        (
            elapsed.as_millis() as u64,
            elapsed.as_micros() as u64,
            result,
        )
    };
    let (
        (rpc_ms, rpc_us, rpc_result),
        (edit_ms, edit_us, edit_result),
        (dap_ms, dap_us, dap_result),
    ) = tokio::join!(rpc_probe, edit_probe, dap_probe);
    assert!(dap_ms < 2000, "DAP threads probe timed out: {dap_ms} ms");
    assert!(dap_result.is_ok(), "DAP threads failed: {dap_result:?}");

    let rpc_summary = match &rpc_result {
        Ok(Ok(value)) => json!({"answered": true, "value": value["result"]}),
        Ok(Err(error)) => json!({"answered": false, "error": error.to_string()}),
        Err(_) => json!({"answered": false, "error": "timeout"}),
    };
    let edit_summary = match &edit_result {
        Ok(Ok(value)) => json!({"answered": true, "value": value["result"]}),
        Ok(Err(error)) => json!({"answered": false, "error": error.to_string()}),
        Err(_) => json!({"answered": false, "error": "timeout"}),
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    println!(
        "U2_PROBE_P04 {}",
        json!({
            "rpc": {"elapsed_ms": rpc_ms, "elapsed_us": rpc_us, "outcome": rpc_summary},
            "edit": {"elapsed_ms": edit_ms, "elapsed_us": edit_us, "outcome": edit_summary},
            "dap": {"elapsed_ms": dap_ms, "elapsed_us": dap_us, "outcome": "answered"},
            "all_elapsed_ms": elapsed_ms,
        })
    );

    // Release the paused target via graceful disconnect and finish the trigger.
    let timeout = Duration::from_secs(5);
    let _ = dap.request("disconnect", json!({}), timeout).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let trigger = tokio::time::timeout(
        Duration::from_secs(5),
        h.session.read_responses(&[h.trigger_id]),
    )
    .await??;
    let trigger_value = parse_tool_response(
        trigger
            .get(&h.trigger_id)
            .ok_or("trigger response missing")?,
    )?;
    assert_eq!(trigger_value["result"], json!("done:6"), "{trigger_value}");
    Ok(())
}

#[tokio::test]
async fn p05_osv_recovery_after_client_disruption() -> Result<(), Box<dyn std::error::Error>> {
    let mut summaries = Vec::new();
    for mode in ["abrupt_client", "graceful_disconnect", "watchdog"] {
        let mut h = start_osv_paused().await?;
        match mode {
            "abrupt_client" => {
                drop(h.dap);
            }
            "graceful_disconnect" => {
                let timeout = Duration::from_secs(2);
                let response = h.dap.request("disconnect", json!({}), timeout).await;
                assert!(response.is_ok(), "graceful disconnect failed: {response:?}");
                drop(h.dap);
            }
            "watchdog" => {
                // A client-side watchdog gives the user a short window, then
                // drops the debug channel without a DAP disconnect.
                tokio::time::sleep(Duration::from_millis(250)).await;
                drop(h.dap);
            }
            other => unreachable!("unknown mode {other}"),
        }

        // Independent probe connection checks the target within 5 seconds.
        let probe_started = Instant::now();
        let edit = tokio::time::timeout(
            Duration::from_secs(5),
            h.probe_edit.call(
                "exec_lua",
                json!({
                    "connection_id": h.probe_edit_connection,
                    "format": "json",
                    "code": format!(
                        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {{'RECOVERED-{mode}'}}); return vim.api.nvim_buf_get_lines(0, 0, 1, false)[1]"
                    )
                }),
            ),
        )
        .await;
        let edit_elapsed = probe_started.elapsed();
        let edit_elapsed_ms = edit_elapsed.as_millis() as u64;
        let edit_elapsed_us = edit_elapsed.as_micros() as u64;
        let edit_value = match edit {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => return Err(format!("{mode}: probe edit failed: {error}").into()),
            Err(_) => return Err(format!("{mode}: probe edit timed out").into()),
        };
        assert_eq!(
            edit_value["result"],
            json!(format!("RECOVERED-{mode}")),
            "{mode}: {edit_value}"
        );
        assert!(
            edit_elapsed_ms < 5000,
            "{mode}: recovery took {edit_elapsed_ms} ms"
        );
        let target_pid = h._target.0.id();
        let alive = std::process::Command::new("kill")
            .args(["-0", &target_pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(alive, "{mode}: target process is not alive");

        let trigger = tokio::time::timeout(
            Duration::from_secs(3),
            h.session.read_responses(&[h.trigger_id]),
        )
        .await;
        let trigger_completed = match trigger {
            Ok(Ok(responses)) => responses
                .get(&h.trigger_id)
                .map(parse_tool_response)
                .transpose()
                .map(|value| {
                    value
                        .and_then(|v| v.get("result").cloned())
                        .unwrap_or(Value::Null)
                })
                .unwrap_or(Value::Null),
            _ => Value::Null,
        };
        summaries.push(json!({
            "mode": mode,
            "recovered_edit_ms": edit_elapsed_ms,
            "recovered_edit_us": edit_elapsed_us,
            "target_alive": alive,
            "trigger_result": trigger_completed,
        }));
        // Stop OSV cleanly on the recovered target, then release processes.
        let _ = exec_lua(
            &mut h.probe_edit,
            &h.probe_edit_connection,
            "pcall(require('osv').stop); return true",
        )
        .await;
    }
    println!("U2_PROBE_P05 {}", Value::Array(summaries));
    Ok(())
}
