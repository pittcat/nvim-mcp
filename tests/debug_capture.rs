//! U3 filtered capture and error evidence tests (C01–C05).
//! Every target is a disposable Neovim process; secrets live only in a test
//! fixture file and raw input is never expected in queues, responses or logs.

mod common;

use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::{McpSession, find_binary};
use serde_json::{Value, json};

const TRANSIENT_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/testdata/debug/runtime/transient.lua"
);

struct Target {
    child: Child,
    socket: String,
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_target(dir: &std::path::Path, name: &str) -> Result<Target, Box<dyn std::error::Error>> {
    let socket = dir.join(format!("{name}.sock"));
    let socket_text = socket.display().to_string();
    let repo = env!("CARGO_MANIFEST_DIR");
    let rtp = format!("lua vim.opt.rtp:append('{repo}')");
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
            return Err(format!("work nvim did not listen on {socket_text}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(Target {
        child,
        socket: socket_text,
    })
}

struct PtyTarget {
    master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Box<dyn std::io::Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    socket: String,
}

impl Drop for PtyTarget {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.master;
    }
}

fn start_pty_target(
    dir: &std::path::Path,
    name: &str,
) -> Result<PtyTarget, Box<dyn std::error::Error>> {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    let socket = dir.join(format!("{name}.sock"));
    let socket_text = socket.display().to_string();
    let repo = env!("CARGO_MANIFEST_DIR");
    let rtp = format!("lua vim.opt.rtp:append('{repo}')");
    let pair = native_pty_system().openpty(PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let mut command = CommandBuilder::new(find_binary("nvim"));
    command.args([
        "--clean",
        "-u",
        "NONE",
        "--listen",
        &socket_text,
        "--cmd",
        &rtp,
    ]);
    command.env("TERM", "xterm-256color");
    let child = pair.slave.spawn_command(command)?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader()?;
    std::thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        while let Ok(read) = std::io::Read::read(&mut reader, &mut buffer) {
            if read == 0 {
                break;
            }
        }
    });
    let writer = pair.master.take_writer()?;
    let started = Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            return Err(format!("pty nvim did not listen on {socket_text}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::sleep(Duration::from_millis(250));
    Ok(PtyTarget {
        master: pair.master,
        writer,
        child,
        socket: socket_text,
    })
}

impl PtyTarget {
    fn type_bytes(&mut self, bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
        self.writer.write_all(bytes)?;
        self.writer.flush()?;
        Ok(())
    }

    fn key(&mut self, key: &str) -> Result<(), Box<dyn std::error::Error>> {
        let bytes: Vec<u8> = match key {
            "<C-x>" => vec![0x18],
            "<C-y>" => vec![0x19],
            other => other.as_bytes().to_vec(),
        };
        self.type_bytes(&bytes)
    }
}

async fn connect_socket(
    session: &mut McpSession,
    socket: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let connected = session.call("connect", json!({"target": socket})).await?;
    Ok(connected["connection_id"].as_str().unwrap().to_string())
}

async fn connect(
    session: &mut McpSession,
    target: &Target,
) -> Result<String, Box<dyn std::error::Error>> {
    let connected = session
        .call("connect", json!({"target": target.socket}))
        .await?;
    Ok(connected["connection_id"].as_str().unwrap().to_string())
}

async fn set_allow(
    session: &mut McpSession,
    connection_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    session
        .call(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "code": "vim.g.nvim_mcp_ui_auto_decision = 'allow'; return true"
            }),
        )
        .await?;
    Ok(())
}

async fn exec_lua(
    session: &mut McpSession,
    connection_id: &str,
    code: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let response = session
        .call(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "format": "json",
                "code": code,
            }),
        )
        .await?;
    Ok(response.get("result").cloned().unwrap_or(response))
}

fn lua_quote(path: &str) -> String {
    path.replace('\\', "\\\\").replace('\'', "\\'")
}

async fn start_capture(
    session: &mut McpSession,
    connection_id: &str,
    scopes: &[&str],
    filters: Option<Value>,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let mut arguments = json!({
        "action": "start",
        "connection_id": connection_id,
        "capture": scopes,
        "duration_ms": 60000,
    });
    if let Some(filters) = filters {
        arguments["filters"] = filters;
    }
    let started = session.call("debug_session", arguments).await?;
    Ok((
        started["data"]["session_id"].as_str().unwrap().to_string(),
        started["data"]["handle_id"].as_str().unwrap().to_string(),
    ))
}

async fn snapshot(
    session: &mut McpSession,
    connection_id: &str,
    handle_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    exec_lua(
        session,
        connection_id,
        &format!(
            "return require('nvim-mcp.recorder').snapshot('{}')",
            handle_id
        ),
    )
    .await
}

async fn wait_true(
    session: &mut McpSession,
    connection_id: &str,
    code: &str,
    timeout_ms: u64,
) -> Result<bool, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let value = exec_lua(session, connection_id, &format!("return ({code})")).await?;
        if value == json!(true) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn read_all(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 100}),
        )
        .await
}

fn read_entries<'a>(read: &'a Value, kind: &str) -> Vec<&'a Value> {
    read["data"]["events"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some(kind))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn c01_transient_float_open_and_close_events_keep_same_winid()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "transient")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, handle_id) =
        start_capture(&mut session, &conn, &["events", "errors", "ui"], None).await?;

    let fixture = lua_quote(TRANSIENT_FIXTURE);
    let started = exec_lua(
        &mut session,
        &conn,
        &format!("local M = dofile('{fixture}'); return M.run_cycles(3, 5)"),
    )
    .await?;
    assert_eq!(started["started"], json!(true), "{started}");
    let done = wait_true(
        &mut session,
        &conn,
        &format!("dofile('{fixture}').state().done == true"),
        3000,
    )
    .await?;
    assert!(done, "transient fixture did not finish");
    let state = exec_lua(
        &mut session,
        &conn,
        &format!("return dofile('{fixture}').state()"),
    )
    .await?;
    assert_eq!(
        state["open_floats"],
        json!(0),
        "final screen must have no float: {state}"
    );
    assert_eq!(state["closed_windows"], json!(3), "{state}");
    let expected_winids: Vec<i64> = state["winids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_i64().unwrap())
        .collect();

    // Status triggers a pull and exposes the summary and authorized UI frame.
    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    let captured = &status["data"]["captured"];
    assert!(
        captured["by_event"]["WinNew"].as_u64().unwrap_or(0) >= 3,
        "{status}"
    );
    assert!(
        captured["by_event"]["WinClosed"].as_u64().unwrap_or(0) >= 3,
        "{status}"
    );
    assert!(
        status["data"]["ui"].is_object(),
        "ui scope must produce a frame: {status}"
    );
    let ui_lines = serde_json::to_string(&status["data"]["ui"]["lines"])?;
    assert!(!ui_lines.contains("zzz-float-marker"), "{ui_lines}");

    let target_snapshot = snapshot(&mut session, &conn, &handle_id).await?;
    assert_eq!(target_snapshot["queue"]["max_entries"], json!(512));
    assert_eq!(target_snapshot["queue"]["max_bytes"], json!(512 * 1024));
    assert_eq!(
        target_snapshot["queue"]["source_total"],
        json!(
            target_snapshot["queue"]["consumed_total"]
                .as_u64()
                .unwrap_or(0)
                + target_snapshot["dropped"]["total"].as_u64().unwrap_or(0)
        ),
        "target queue accounting must add up: {target_snapshot}"
    );
    let read = read_all(&mut session, &session_id).await?;
    let events = read_entries(&read, "event");
    let mut opened = Vec::new();
    let mut closed = Vec::new();
    for event in &events {
        match event["event"].as_str() {
            Some("WinNew") => opened.push(event["win"].as_i64().unwrap_or(-1)),
            Some("WinClosed") => closed.push(event["win"].as_i64().unwrap_or(-1)),
            _ => {}
        }
    }
    for winid in &expected_winids {
        assert!(
            opened.contains(winid),
            "WinNew missing winid {winid}: {events:?}"
        );
        assert!(
            closed.contains(winid),
            "WinClosed missing winid {winid}: {events:?}"
        );
    }
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn c02_selected_and_recursive_mappings_stay_filtered_and_unknown_source()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut target = start_pty_target(dir.path(), "keys")?;
    let mut session = McpSession::start().await?;
    let conn = connect_socket(&mut session, &target.socket).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        "vim.g.selected_hits = 0; vim.keymap.set('n', '<C-x>', function() vim.g.selected_hits = vim.g.selected_hits + 1 end, { noremap = true }); vim.keymap.set('n', '<C-y>', '<C-x>', { remap = true }); return true",
    )
    .await?;
    let (_session_id, _handle_id) = start_capture(
        &mut session,
        &conn,
        &["events", "errors", "keys"],
        Some(json!({
            "keymap_allowlist": [
                {"lhs": "<C-x>", "action": "selected-action"},
                {"lhs": "<C-y>", "action": "recursive-action"}
            ]
        })),
    )
    .await?;

    // Real terminal key input for the selected and recursive mappings.
    target.key("<C-x>")?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    target.key("<C-y>")?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let hits = exec_lua(&mut session, &conn, "return vim.g.selected_hits").await?;
    assert!(
        hits.as_i64().unwrap_or(0) >= 2,
        "selected/recursive mappings did not execute: {hits}"
    );
    // Programmatically injected keys start with an empty pre-mapping stream;
    // they must not be attributed to the user or matched by guess.
    exec_lua(
        &mut session,
        &conn,
        "local x = vim.api.nvim_replace_termcodes('<C-x>', true, false, true); vim.api.nvim_feedkeys(x, 'x', false); vim.api.nvim_feedkeys('j', 'x', false); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let snapshot = read_all(&mut session, &_session_id).await?;
    let keys = read_entries(&snapshot, "key");
    assert!(!keys.is_empty(), "no key events: {snapshot}");
    let actions: Vec<String> = keys
        .iter()
        .filter_map(|entry| entry["action"].as_str().map(str::to_string))
        .collect();
    assert!(actions.contains(&"selected-action".to_string()), "{keys:?}");
    assert!(
        actions.contains(&"recursive-action".to_string()),
        "{keys:?}"
    );
    assert!(
        !actions.contains(&"j".to_string()),
        "unlisted key leaked: {keys:?}"
    );
    for entry in &keys {
        assert_eq!(entry["source"], json!("unknown"), "{entry}");
        assert!(
            entry["mapping"] == json!("selected")
                || entry["mapping"] == json!("recursive_unresolved")
                || entry["mapping"] == json!("unresolved"),
            "{entry}"
        );
        assert!(
            entry.get("typed").is_none(),
            "raw typed text stored: {entry}"
        );
        assert!(entry.get("key").is_none(), "raw key stored: {entry}");
    }
    let recursive = keys
        .iter()
        .find(|entry| entry["action"] == json!("recursive-action"))
        .unwrap();
    assert_eq!(recursive["mapping"], json!("recursive_unresolved"));
    assert_eq!(
        keys.iter()
            .filter(|entry| entry["action"] == json!("selected-action"))
            .count(),
        1,
        "synthetic input must not add a second selected event: {keys:?}"
    );
    assert!(
        snapshot["data"]["summary"]["coverage"]["keys"]
            .as_str()
            .unwrap()
            .contains("unknown")
    );
    session.close().await;
    Ok(())
}

fn contains_secret(text: &str, secret: &str) -> bool {
    if text.contains(secret) {
        return true;
    }
    // Also reject fragments long enough to reassemble the fake key.
    for start in 0..=secret.len().saturating_sub(8) {
        if let Some(fragment) = secret.get(start..start + 8)
            && text.contains(fragment)
        {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn c03_raw_typed_text_is_never_collected_or_returned()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "privacy")?;
    let secret = "ZXQ7K2M9V4P1R8T6";
    let secret_file = dir.path().join("secret-input.txt");
    std::fs::write(&secret_file, secret)?;
    let log_file = dir.path().join("server.log");
    let log_text = log_file.display().to_string();
    let mut session = McpSession::start_with_options(
        &[
            "--connect",
            "manual",
            "--log-file",
            &log_text,
            "--log-level",
            "debug",
        ],
        &[],
        None,
    )
    .await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "vim.g.c03_secret = table.concat(vim.fn.readfile('{}'), '\\n'); vim.keymap.set('n', '<C-x>', '<Nop>', {{ noremap = true }}); return true",
            lua_quote(&secret_file.display().to_string())
        ),
    )
    .await?;
    let (session_id, handle_id) = start_capture(
        &mut session,
        &conn,
        &["events", "errors", "keys"],
        Some(json!({"keymap_allowlist": [{"lhs": "<C-x>", "action": "privacy-mapping"}]})),
    )
    .await?;

    // Exercise an allowlisted mapping so the queue is non-empty.
    exec_lua(
        &mut session,
        &conn,
        "local x = vim.api.nvim_replace_termcodes('<C-x>', true, false, true); vim.api.nvim_feedkeys(x, 'x', false); return true",
    )
    .await?;
    // Insert mode.
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {''}); vim.api.nvim_input('i' .. vim.g.c03_secret .. '<Esc>'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let inserted = exec_lua(
        &mut session,
        &conn,
        "return vim.api.nvim_get_current_line() == vim.g.c03_secret",
    )
    .await?;
    assert_eq!(
        inserted,
        json!(true),
        "insert action did not type the fake secret"
    );
    // Command-line mode, cancelled without executing.
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_input(':' .. vim.g.c03_secret .. '<Esc>'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Terminal buffer input.
    let terminal_ok = exec_lua(
        &mut session,
        &conn,
        "local buf = vim.api.nvim_create_buf(false, true); vim.api.nvim_set_current_buf(buf); local ok = pcall(vim.fn.termopen, {'/bin/cat'}); if ok then vim.cmd('startinsert') end; vim.g.c03_terminal_buf = buf; return ok",
    )
    .await?;
    assert_eq!(terminal_ok, json!(true), "terminal action could not start");
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_input(vim.g.c03_secret); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_input('<C-\\\\><C-n>'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Paste.
    exec_lua(
        &mut session,
        &conn,
        "pcall(vim.api.nvim_buf_delete, vim.g.c03_terminal_buf, { force = true }); vim.api.nvim_buf_set_lines(0, 0, -1, false, {''}); vim.api.nvim_feedkeys('i', 'x', false); vim.api.nvim_paste(vim.g.c03_secret, true, -1); vim.api.nvim_feedkeys('<Esc>', 'x', false); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Prompt input.
    let prompt_ok = exec_lua(
        &mut session,
        &conn,
        "local keys = vim.api.nvim_replace_termcodes(vim.g.c03_secret .. '\\r', true, false, true); vim.api.nvim_feedkeys(keys, 'nt', false); local value = vim.fn.input('Prompt: '); return value == vim.g.c03_secret",
    )
    .await?;
    assert_eq!(
        prompt_ok,
        json!(true),
        "prompt action did not receive input"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;

    exec_lua(&mut session, &conn, "vim.cmd('new'); return true").await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let target_snapshot = snapshot(&mut session, &conn, &handle_id).await?;
    let snapshot_text = serde_json::to_string(&target_snapshot)?;
    assert!(
        !contains_secret(&snapshot_text, secret),
        "target queue leaked secret: {snapshot_text}"
    );
    let read = read_all(&mut session, &session_id).await?;
    let read_text = serde_json::to_string(&read)?;
    assert!(
        !contains_secret(&read_text, secret),
        "read response leaked secret: {read_text}"
    );
    assert!(
        !read["data"]["events"]
            .as_array()
            .map(Vec::is_empty)
            .unwrap_or(true),
        "capture should have consumed events: {read}"
    );
    let keys = read_entries(&read, "key");
    for entry in &keys {
        assert_eq!(entry["source"], json!("unknown"));
        assert!(entry.get("text").is_none() && entry.get("typed").is_none());
    }

    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    let status_text = serde_json::to_string(&status)?;
    assert!(
        !contains_secret(&status_text, secret),
        "status response leaked secret: {status_text}"
    );
    assert_eq!(
        status["data"]["ui"],
        Value::Null,
        "UI was not authorized and must not be collected: {status}"
    );

    let stopped = session
        .call(
            "debug_session",
            json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    let stopped_text = serde_json::to_string(&stopped)?;
    assert!(
        !contains_secret(&stopped_text, secret),
        "stop response leaked secret: {stopped_text}"
    );
    let cleared = session
        .call(
            "debug_session",
            json!({"action": "clear", "session_id": session_id}),
        )
        .await?;
    let cleared_text = serde_json::to_string(&cleared)?;
    assert!(
        !contains_secret(&cleared_text, secret),
        "clear response leaked secret: {cleared_text}"
    );

    tokio::time::sleep(Duration::from_millis(100)).await;
    if let Ok(log) = std::fs::read_to_string(&log_file)
        && contains_secret(&log, secret)
    {
        let mut redacted = log.replace(secret, "<REDACTED>");
        for start in 0..=secret.len().saturating_sub(8) {
            if let Some(fragment) = secret.get(start..start + 8) {
                redacted = redacted.replace(fragment, "<FRAGMENT>");
            }
        }
        let lines: Vec<&str> = redacted
            .lines()
            .filter(|line| line.contains("<REDACTED>") || line.contains("<FRAGMENT>"))
            .take(8)
            .collect();
        panic!(
            "server log leaked secret:
{}",
            lines.join("\n")
        );
    }
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn c04_error_evidence_is_incremental_and_marks_coverage_limits()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "errors")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    // Error before capture starts must not appear as new evidence.
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_err_writeln('E124: before-start-marker'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let (session_id, _handle_id) =
        start_capture(&mut session, &conn, &["events", "errors"], None).await?;

    // Repeated visible error after start.
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_err_writeln('E123: repeated-marker'); vim.api.nvim_err_writeln('E123: repeated-marker'); return true",
    )
    .await?;
    // Asynchronous Lua error visible in messages.
    exec_lua(
        &mut session,
        &conn,
        "vim.schedule(function() error('async-boom-marker') end); vim.wait(120, function() return false end, 10); return true",
    )
    .await?;
    // Caught exception with no message: no new visible signal.
    exec_lua(
        &mut session,
        &conn,
        "local ok, err = pcall(function() error('hidden-caught-marker') end); return { ok = ok, err = tostring(err) }",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(350)).await;

    let read = read_all(&mut session, &session_id).await?;
    let snapshot = read["data"].clone();
    let errors = read_entries(&read, "error");
    let messages: Vec<String> = errors
        .iter()
        .filter_map(|entry| entry["message"].as_str().map(str::to_string))
        .collect();
    let joined = messages.join("\n");
    assert!(
        !errors
            .iter()
            .any(|entry| entry["error_code"] == json!("E124")),
        "pre-start error was reported as new: {errors:?}"
    );
    let repeat_count = errors
        .iter()
        .filter(|entry| entry["error_code"] == json!("E123"))
        .count();
    assert_eq!(repeat_count, 2, "repeated error count: {errors:?}");
    assert!(
        errors
            .iter()
            .any(|entry| entry["error_code"].is_null() && entry["error_class"].as_str().is_some()),
        "async error missing: {errors:?}"
    );
    assert_eq!(
        errors.len(),
        3,
        "unexpected extra error entries: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .all(|entry| entry["message_redacted"] == json!(true)),
        "error messages must be redacted: {errors:?}"
    );
    assert!(
        !joined.contains("before-start-marker")
            && !joined.contains("repeated-marker")
            && !joined.contains("async-boom-marker")
            && !joined.contains("hidden-caught-marker"),
        "raw error text leaked into messages: {messages:?}"
    );
    assert!(
        snapshot["summary"]["coverage"]["caught_exceptions"]
            .as_str()
            .unwrap_or_default()
            .contains("caught Lua exceptions"),
        "coverage limitation missing: {snapshot}"
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn c05_collector_faults_and_message_clear_report_gaps_without_breaking_user_actions()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "gaps")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        "vim.g.user_mapping_hits = 0; vim.g.user_winnew_hits = 0; vim.keymap.set('n', '<C-x>', function() vim.g.user_mapping_hits = vim.g.user_mapping_hits + 1 end, { noremap = true }); vim.api.nvim_create_autocmd('WinNew', { callback = function() vim.g.user_winnew_hits = vim.g.user_winnew_hits + 1 end }); return true",
    )
    .await?;
    let (session_id, _handle_id) = start_capture(
        &mut session,
        &conn,
        &["events", "errors", "keys"],
        Some(json!({"keymap_allowlist": [{"lhs": "<C-x>", "action": "fault-mapping"}]})),
    )
    .await?;

    // Fault in the events callback: the user's autocmd still runs, gap recorded.
    exec_lua(
        &mut session,
        &conn,
        "vim.g.nvim_mcp_recorder_fault = 'events_callback'; vim.cmd('new'); return true",
    )
    .await?;
    let winnew_hits = exec_lua(&mut session, &conn, "return vim.g.user_winnew_hits").await?;
    assert_eq!(
        winnew_hits,
        json!(1),
        "user WinNew autocmd was affected by collector fault"
    );
    // Fault in the keys callback: the user's mapping still runs, gap recorded.
    exec_lua(
        &mut session,
        &conn,
        "vim.g.nvim_mcp_recorder_fault = 'keys_callback'; local x = vim.api.nvim_replace_termcodes('<C-x>', true, false, true); vim.api.nvim_feedkeys(x, 'x', false); return true",
    )
    .await?;
    let mapping_hits = exec_lua(&mut session, &conn, "return vim.g.user_mapping_hits").await?;
    assert_eq!(
        mapping_hits,
        json!(1),
        "user mapping was affected by collector fault"
    );
    exec_lua(
        &mut session,
        &conn,
        "vim.g.nvim_mcp_recorder_fault = nil; local x = vim.api.nvim_replace_termcodes('<C-x>', true, false, true); vim.api.nvim_feedkeys(x, 'x', false); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Clear message history: explicit gap, later error still captured.
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_err_writeln('E126: before-clear-marker'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    exec_lua(
        &mut session,
        &conn,
        "vim.cmd('messages clear'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_err_writeln('E125: after-clear-marker'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(180)).await;

    let read = read_all(&mut session, &session_id).await?;
    let snapshot = read["data"].clone();
    let gaps = snapshot["summary"]["gaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        gaps.iter()
            .any(|gap| gap["channel"] == json!("events_callback")
                && gap["reason"] == json!("collector_error")),
        "events collector gap missing: {gaps:?}"
    );
    assert!(
        gaps.iter()
            .any(|gap| gap["channel"] == json!("keys_callback")
                && gap["reason"] == json!("collector_error")),
        "keys collector gap missing: {gaps:?}"
    );
    assert!(
        gaps.iter().any(|gap| gap["channel"] == json!("errors_poll")
            && gap["reason"] == json!("message_history_reset")),
        "message history reset gap missing: {gaps:?}"
    );
    let errors = read_entries(&read, "error");
    assert!(
        errors
            .iter()
            .any(|entry| entry["error_code"] == json!("E125")),
        "post-clear error missing: {errors:?}"
    );
    assert!(
        !errors
            .iter()
            .any(|entry| entry["error_code"] == json!("E126")
                && entry["receive_seq"].as_u64()
                    > errors
                        .iter()
                        .find(|entry| entry["error_code"] == json!("E125"))
                        .and_then(|entry| entry["receive_seq"].as_u64())),
        "pre-clear error reappeared after clear: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .all(|entry| entry["message_redacted"] == json!(true)
                && !entry["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("clear-marker")),
        "raw clear markers leaked: {errors:?}"
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn c06_error_secrets_never_reach_queues_responses_or_logs()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "error-privacy")?;
    let secret = "SEARCH-CANARY-7Q9X";
    let secret_file = dir.path().join("error-secret.txt");
    std::fs::write(&secret_file, secret)?;
    let log_file = dir.path().join("server.log");
    let log_text = log_file.display().to_string();
    let mut session = McpSession::start_with_options(
        &[
            "--connect",
            "manual",
            "--log-file",
            &log_text,
            "--log-level",
            "debug",
        ],
        &[],
        None,
    )
    .await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, handle_id) =
        start_capture(&mut session, &conn, &["events", "errors"], None).await?;

    // Read the synthetic secret from the target file so the logged MCP request
    // itself never carries the canary.
    let setup = exec_lua(
        &mut session,
        &conn,
        &format!(
            "vim.g.err_secret = table.concat(vim.fn.readfile('{}'), '\\n'); return vim.g.err_secret == ''",
            lua_quote(&secret_file.display().to_string())
        ),
    )
    .await?;
    assert_eq!(setup, json!(false));
    let generated = exec_lua(
        &mut session,
        &conn,
        &format!(
            r#"
            local s = vim.g.err_secret
            vim.api.nvim_input('/' .. s .. '<CR>')
            vim.wait(120, function() return false end, 10)
            vim.api.nvim_input(':NoSuchCommand ' .. s .. '<CR>')
            vim.wait(120, function() return false end, 10)
            vim.schedule(function() error('ASYNC-' .. s) end)
            vim.wait(200, function() return false end, 10)
            return require('nvim-mcp.recorder').snapshot('{handle_id}')
            "#
        ),
    )
    .await?;
    assert!(
        !contains_secret(&serde_json::to_string(&generated)?, secret),
        "target queue leaked error text: {generated}"
    );
    tokio::time::sleep(Duration::from_millis(250)).await;

    let snapshot = snapshot(&mut session, &conn, &handle_id).await?;
    assert!(
        !contains_secret(&serde_json::to_string(&snapshot)?, secret),
        "late target queue leaked error text: {snapshot}"
    );
    let read = read_all(&mut session, &session_id).await?;
    assert!(
        !contains_secret(&serde_json::to_string(&read)?, secret),
        "read response leaked error text: {read}"
    );
    let errors = read_entries(&read, "error");
    assert!(!errors.is_empty(), "no error evidence captured: {read}");
    assert!(
        errors
            .iter()
            .any(|entry| entry["error_code"] == json!("E486")),
        "failed search error code missing: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .all(|entry| entry["message_redacted"] == json!(true)),
        "error entries must be redacted: {errors:?}"
    );
    let wait = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": 0,
                "until": ["error"],
                "timeout_ms": 100
            }),
        )
        .await?;
    assert!(
        !contains_secret(&serde_json::to_string(&wait)?, secret),
        "wait response leaked error text: {wait}"
    );
    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    assert!(
        !contains_secret(&serde_json::to_string(&status)?, secret),
        "status response leaked error text: {status}"
    );
    let draft = session
        .call(
            "debug_session",
            json!({"action": "draft", "session_id": session_id}),
        )
        .await?;
    assert!(
        !contains_secret(&serde_json::to_string(&draft)?, secret),
        "draft response leaked error text: {draft}"
    );
    assert_eq!(draft["data"]["auto_executable"], json!(false));
    session.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    if let Ok(log) = std::fs::read_to_string(&log_file) {
        assert!(
            !contains_secret(&log, secret),
            "server log leaked error text"
        );
    }
    Ok(())
}
