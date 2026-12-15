//! End-to-end checks of the built CLI: stdio logging, stdout protocol purity,
//! failure exits and streamable HTTP mode.

use std::{
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_nvim-mcp")
}

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"server-cli-test","version":"1.0"}}}"#;
const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
const TOOLS_LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

async fn run_stdio(cwd: &Path, args: &[&str], requests: &[&str]) -> (ExitStatus, String, String) {
    let mut child = tokio::process::Command::new(binary())
        .args(args)
        .current_dir(cwd)
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nvim-mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let stderr_reader = tokio::spawn(async move {
        let mut text = String::new();
        BufReader::new(stderr)
            .read_to_string(&mut text)
            .await
            .expect("read stderr");
        text
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut collected = Vec::new();
    for request in requests {
        stdin
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("write request");
        stdin.flush().await.expect("flush request");
        if request.contains("notifications/") {
            continue;
        }
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("response timeout")
            .expect("read response line")
            .expect("response line present");
        collected.push(line);
    }
    drop(stdin);
    loop {
        match tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await {
            Ok(Ok(Some(line))) => collected.push(line),
            Ok(Ok(None)) => break,
            Ok(Err(error)) => panic!("read stdout: {error}"),
            Err(_) => panic!("stdout did not close after stdin closed"),
        }
    }
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("server exit timeout")
        .expect("wait for server");
    let stderr = stderr_reader.await.expect("stderr task");
    (status, collected.join("\n"), stderr)
}

fn parse_frames(stdout: &str) -> Vec<serde_json::Value> {
    let mut frames = Vec::new();
    for line in stdout.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("non-protocol stdout line {line:?}: {error}"));
        assert_eq!(
            value["jsonrpc"],
            serde_json::json!("2.0"),
            "stdout line is not a JSON-RPC frame: {line:?}"
        );
        frames.push(value);
    }
    frames
}

fn assert_protocol_exchange(stdout: &str) {
    let frames = parse_frames(stdout);
    assert!(
        frames
            .iter()
            .any(|frame| frame["id"] == 1 && frame["result"]["serverInfo"].is_object()),
        "initialize response missing: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|frame| frame["id"] == 2 && frame["result"]["tools"].is_array()),
        "tools/list response missing: {frames:?}"
    );
}

#[tokio::test]
async fn stdio_writes_relative_log_file_and_keeps_stdout_protocol_only() {
    let temp = tempfile::TempDir::new().unwrap();
    let (status, stdout, stderr) = run_stdio(
        temp.path(),
        &[
            "--connect",
            "manual",
            "--log-file",
            "relative.log",
            "--log-level",
            "info",
        ],
        &[INITIALIZE, INITIALIZED, TOOLS_LIST],
    )
    .await;
    assert!(status.success(), "status: {status:?}, stderr: {stderr}");
    assert_protocol_exchange(&stdout);
    assert!(
        stderr.trim().is_empty(),
        "stderr must stay quiet when logging to a file: {stderr}"
    );

    let log = temp.path().join("relative.log");
    let text = std::fs::read_to_string(&log).expect("relative log file");
    assert!(text.contains("Starting nvim-mcp v"), "{text}");
    assert!(text.contains("Manual connection mode"), "{text}");
    assert!(text.contains("Starting Neovim server on stdio"), "{text}");
    assert!(
        !text.contains("DEBUG"),
        "log level info should filter debug lines: {text}"
    );
}

#[tokio::test]
async fn stdio_writes_absolute_log_file_and_flushes_on_normal_exit() {
    let temp = tempfile::TempDir::new().unwrap();
    let log = temp.path().join("logs").join("nested").join("absolute.log");
    let log_text = log.to_string_lossy().into_owned();
    let (status, stdout, stderr) = run_stdio(
        temp.path(),
        &[
            "--connect",
            "manual",
            "--log-file",
            &log_text,
            "--log-level",
            "info",
        ],
        &[INITIALIZE, INITIALIZED, TOOLS_LIST],
    )
    .await;
    assert!(status.success(), "status: {status:?}, stderr: {stderr}");
    assert_protocol_exchange(&stdout);
    assert!(
        log.is_file(),
        "missing absolute log file {}",
        log.display()
    );
    let text = std::fs::read_to_string(&log).expect("absolute log file");
    assert!(text.contains("Starting nvim-mcp v"), "{text}");
    assert!(
        text.contains("Neovim server started, waiting for connections"),
        "normal exit must flush the non-blocking writer: {text}"
    );
}

#[test]
fn stdio_invalid_log_parent_fails_with_clear_stderr_and_nonzero_exit() {
    let temp = tempfile::TempDir::new().unwrap();
    let blocker = temp.path().join("not-a-directory");
    std::fs::write(&blocker, "file").unwrap();
    let log = blocker.join("child.log");
    let output = Command::new(binary())
        .args([
            "--connect",
            "manual",
            "--log-file",
            log.to_str().unwrap(),
        ])
        .current_dir(temp.path())
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .output()
        .expect("run nvim-mcp with invalid log parent");
    assert!(!output.status.success(), "must exit non-zero");
    assert!(
        output.stdout.is_empty(),
        "stdout must not contain error diagnostics: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot create log directory"), "{stderr}");
    assert!(stderr.contains("not-a-directory"), "{stderr}");

    // An existing directory at the log path is also an open failure.
    let output = Command::new(binary())
        .args([
            "--connect",
            "manual",
            "--log-file",
            temp.path().to_str().unwrap(),
        ])
        .current_dir(temp.path())
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .output()
        .expect("run nvim-mcp with directory log path");
    assert!(!output.status.success(), "must exit non-zero");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot open log file"), "{stderr}");
}

#[tokio::test]
async fn stdio_without_log_file_stays_quiet_and_stdout_only_has_protocol() {
    let temp = tempfile::TempDir::new().unwrap();
    let (status, stdout, stderr) = run_stdio(
        temp.path(),
        &["--connect", "manual", "--log-level", "debug"],
        &[INITIALIZE, INITIALIZED, TOOLS_LIST],
    )
    .await;
    assert!(status.success(), "status: {status:?}, stderr: {stderr}");
    assert_protocol_exchange(&stdout);
    assert!(
        stderr.trim().is_empty(),
        "stdio without --log-file must stay quiet: {stderr}"
    );
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port");
    listener.local_addr().unwrap().port()
}

async fn wait_for_port(port: u16) {
    let start = Instant::now();
    loop {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return;
        }
        if start.elapsed() > Duration::from_secs(10) {
            panic!("HTTP server did not listen on port {port}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn response_json(body: &str) -> serde_json::Value {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body.trim()) {
        return value;
    }
    body.lines()
        .rev()
        .find_map(|line| {
            let data = line.strip_prefix("data:")?.trim();
            serde_json::from_str(data).ok()
        })
        .unwrap_or_else(|| panic!("no JSON in HTTP body: {body:?}"))
}

#[cfg(unix)]
fn interrupt(pid: u32) {
    let status = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .expect("send SIGINT");
    assert!(status.success(), "kill -INT failed: {status:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn http_cli_session_protocol_and_file_logging() {
    let temp = tempfile::TempDir::new().unwrap();
    let log = temp.path().join("http.log");
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let url = format!("http://{addr}/mcp");
    let child = tokio::process::Command::new(binary())
        .args([
            "--connect",
            "manual",
            "--http-port",
            &port.to_string(),
            "--log-file",
            log.to_str().unwrap(),
            "--log-level",
            "info",
        ])
        .current_dir(temp.path())
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn HTTP nvim-mcp");
    let pid = child.id().expect("pid");
    wait_for_port(port).await;

    let client = reqwest::Client::new();

    // initialize
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(INITIALIZE)
        .send()
        .await
        .expect("initialize request");
    assert_eq!(response.status(), 200);
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .expect("session id");
    let body = response.text().await.unwrap();
    let init = response_json(&body);
    assert!(init["result"]["serverInfo"].is_object(), "{init}");

    // initialized notification
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session)
        .body(INITIALIZED)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 202);

    // tools/list
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session)
        .body(TOOLS_LIST)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    let tools = response_json(&body);
    assert!(
        tools["result"]["tools"]
            .as_array()
            .is_some_and(|items| items.iter().any(|tool| tool["name"] == "list_instances")),
        "{tools}"
    );

    // A read-only tool call.
    let call = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "list_instances", "arguments": {} },
    })
    .to_string();
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session)
        .body(call)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    let result = response_json(&body);
    assert!(result["result"]["content"].is_array(), "{result}");
    assert_ne!(result["result"]["isError"], serde_json::json!(true), "{result}");

    // Close the session explicitly.
    let response = client
        .delete(&url)
        .header("mcp-session-id", &session)
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "DELETE session status: {}",
        response.status()
    );

    interrupt(pid);
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("HTTP server exit timeout")
        .expect("wait HTTP server");
    assert!(
        output.status.success(),
        "SIGINT should exit cleanly: {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "HTTP diagnostics must not write to stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let text = std::fs::read_to_string(&log).expect("HTTP log file");
    assert!(text.contains("Starting nvim-mcp v"), "{text}");
    assert!(
        text.contains(&format!("Starting HTTP server on {addr}")),
        "{text}"
    );
    assert!(text.contains("HTTP request: POST"), "{text}");
    assert!(text.contains("HTTP response: 200 OK"), "{text}");
}

#[cfg(unix)]
#[tokio::test]
async fn http_cli_without_log_file_writes_diagnostics_to_stderr_not_stdout() {
    let temp = tempfile::TempDir::new().unwrap();
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let url = format!("http://{addr}/mcp");
    let child = tokio::process::Command::new(binary())
        .args([
            "--connect",
            "manual",
            "--http-port",
            &port.to_string(),
            "--log-level",
            "info",
        ])
        .current_dir(temp.path())
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn HTTP nvim-mcp");
    let pid = child.id().expect("pid");
    wait_for_port(port).await;

    let response = reqwest::Client::new()
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(INITIALIZE)
        .send()
        .await
        .expect("initialize request");
    assert_eq!(response.status(), 200);

    interrupt(pid);
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("HTTP server exit timeout")
        .expect("wait HTTP server");
    assert!(output.status.success());
    assert!(
        output.stdout.is_empty(),
        "default diagnostics must not go to stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Starting nvim-mcp v"), "{stderr}");
    assert!(
        stderr.contains(&format!("Starting HTTP server on {addr}")),
        "{stderr}"
    );
}
