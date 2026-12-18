//! U4 timeline, wait and marker integration tests (T01–T06).
//! Targets are disposable Neovim processes; a driver MCP session performs
//! target-side commands while the primary session drives debug_session.

mod common;

use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::{McpSession, find_binary};
use serde_json::{Value, json};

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

async fn start_capture(
    session: &mut McpSession,
    connection_id: &str,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let started = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": connection_id,
                "capture": ["events", "errors"],
                "duration_ms": 60000,
            }),
        )
        .await?;
    Ok((
        started["data"]["session_id"].as_str().unwrap().to_string(),
        started["data"]["handle_id"].as_str().unwrap().to_string(),
    ))
}

async fn local_mark(
    driver: &mut McpSession,
    connection_id: &str,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    exec_lua(
        driver,
        connection_id,
        &format!("vim.cmd('NvimMcpDebugMark {label}'); return true"),
    )
    .await?;
    Ok(())
}

async fn tool_call_response(response: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    if let Some(error) = response.get("error") {
        return Err(format!("tool error: {error}").into());
    }
    let text = response
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(serde_json::from_str(text).unwrap_or_else(|_| response.clone()))
}

fn record_seqs(value: &Value) -> Vec<u64> {
    value["data"]["events"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["receive_seq"].as_u64())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn t01_marks_before_during_and_after_wait_are_located_by_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "marks")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, _handle) = start_capture(&mut session, &conn).await?;

    // Mark before the wait starts.
    local_mark(&mut driver, &driver_conn, "before-wait").await?;
    let before = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": 0,
                "until": ["marker"],
                "timeout_ms": 2000
            }),
        )
        .await?;
    assert_eq!(before["data"]["matched"], json!(true), "{before}");
    assert_eq!(before["data"]["event"]["type"], json!("marker"));
    assert_eq!(before["data"]["event"]["origin"], json!("local"));
    assert_eq!(before["data"]["event"]["label"], json!("before-wait"));
    let first_cursor = before["data"]["cursor"].as_u64().unwrap();

    // Mark arriving while a wait is already subscribed (sent concurrently).
    let wait_id = session
        .send_call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": first_cursor,
                "until": ["marker"],
                "timeout_ms": 3000
            }),
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    local_mark(&mut driver, &driver_conn, "during-wait").await?;
    let responses = session.read_responses(&[wait_id]).await?;
    let during = tool_call_response(responses.get(&wait_id).unwrap()).await?;
    assert_eq!(during["data"]["matched"], json!(true), "{during}");
    assert_eq!(during["data"]["event"]["label"], json!("during-wait"));
    let second_cursor = during["data"]["cursor"].as_u64().unwrap();
    assert!(second_cursor > first_cursor);

    // Wait timeout, then a mark arrives after the wait; the same `after` finds it.
    let empty = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": second_cursor,
                "until": ["marker"],
                "timeout_ms": 120
            }),
        )
        .await?;
    assert_eq!(empty["data"]["matched"], json!(false), "{empty}");
    assert_eq!(empty["data"]["timed_out"], json!(true));
    assert_eq!(empty["data"]["cursor"], json!(second_cursor));
    local_mark(&mut driver, &driver_conn, "after-wait").await?;
    let after = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": second_cursor,
                "until": ["marker"],
                "timeout_ms": 2000
            }),
        )
        .await?;
    assert_eq!(after["data"]["matched"], json!(true), "{after}");
    assert_eq!(after["data"]["event"]["label"], json!("after-wait"));
    assert!(after["data"]["cursor"].as_u64().unwrap() > second_cursor);

    // Agent marker is distinguished from the local markers.
    let agent_mark = session
        .call(
            "debug_session",
            json!({"action": "mark", "session_id": session_id, "label": "agent-marker"}),
        )
        .await?;
    assert_eq!(agent_mark["data"]["marked"], json!(true), "{agent_mark}");
    assert_eq!(agent_mark["data"]["marker"]["origin"], json!("agent"));
    let agent_cursor = agent_mark["data"]["cursor"].as_u64().unwrap();
    let agent_wait = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": agent_cursor - 1,
                "until": ["marker"],
                "timeout_ms": 500
            }),
        )
        .await?;
    assert_eq!(agent_wait["data"]["event"]["origin"], json!("agent"));
    assert_eq!(agent_wait["data"]["event"]["label"], json!("agent-marker"));
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn t02_cancel_timeout_and_duplicate_read_do_not_stop_collection()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "wait")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, _handle) = start_capture(&mut session, &conn).await?;

    // Cancel a pending wait from the client side (drop the response future).
    let cancelled = tokio::time::timeout(
        Duration::from_millis(80),
        session.call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": 0,
                "until": ["hit"],
                "timeout_ms": 1500
            }),
        ),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "wait should still be pending when cancelled"
    );

    // Empty wait times out with the last cursor and does not stop collection.
    let started = Instant::now();
    let empty = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": 0,
                "until": ["hit"],
                "timeout_ms": 120
            }),
        )
        .await?;
    assert_eq!(empty["data"]["matched"], json!(false), "{empty}");
    assert_eq!(empty["data"]["timed_out"], json!(true));
    assert_eq!(empty["data"]["state"], json!("recording"));
    assert!(
        started.elapsed() >= Duration::from_millis(80),
        "wait returned too early"
    );
    let empty_cursor = empty["data"]["cursor"].as_u64().unwrap();

    // Duplicate reads return the same records and do not stop capture.
    let first = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 10}),
        )
        .await?;
    let second = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 10}),
        )
        .await?;
    assert_eq!(first["data"]["summary"], second["data"]["summary"]);
    assert_eq!(record_seqs(&first), record_seqs(&second));

    // New events after the cancelled/empty wait are still collected.
    local_mark(&mut driver, &driver_conn, "after-cancel").await?;
    let wait = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": empty_cursor,
                "until": ["marker"],
                "timeout_ms": 2000
            }),
        )
        .await?;
    assert_eq!(wait["data"]["matched"], json!(true), "{wait}");
    assert_eq!(wait["data"]["event"]["label"], json!("after-cancel"));
    let after = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 10}),
        )
        .await?;
    assert!(!record_seqs(&after).is_empty());
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn t03_capacity_eviction_truncation_and_stale_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "overflow")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, handle_id) = start_capture(&mut session, &conn).await?;

    // Generate enough target events to overflow the 512-entry target queue
    // and capture a single oversized error message.
    exec_lua(
        &mut driver,
        &driver_conn,
        "for _ = 1, 600 do vim.cmd('doautocmd WinEnter') end; vim.api.nvim_err_writeln('E2000: ' .. string.rep('Z', 5000)); return true",
    )
    .await?;
    let snapshot = exec_lua(
        &mut session,
        &conn,
        &format!("return require('nvim-mcp.recorder').snapshot('{handle_id}')"),
    )
    .await?;
    assert_eq!(snapshot["queue"]["max_entries"], json!(512));
    assert_eq!(snapshot["queue"]["max_bytes"], json!(512 * 1024));
    assert!(
        snapshot["dropped"]["total"].as_u64().unwrap_or(0) > 0,
        "target queue should report dropped entries: {}",
        snapshot["dropped"]
    );
    assert!(
        snapshot["entries"].as_array().unwrap().len() <= 512,
        "target queue exceeded entry cap"
    );
    assert!(
        snapshot["queue"]["bytes"].as_u64().unwrap_or(0) <= 512 * 1024,
        "target queue exceeded byte cap"
    );

    // Let the monitor pull a bounded batch, then take a cursor from a first page.
    tokio::time::sleep(Duration::from_millis(450)).await;
    let first_page = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 5}),
        )
        .await?;
    let stale_cursor = first_page["data"]["next_cursor"]
        .as_str()
        .unwrap_or_else(|| panic!("expected next_cursor in {first_page}"))
        .to_string();
    assert!(first_page["page"]["returned"].as_u64().unwrap() <= 100);
    assert!(serde_json::to_vec(&first_page)?.len() <= 64 * 1024);

    // Push the Rust timeline past its 2000-entry capacity in pulled batches.
    for _ in 0..5 {
        exec_lua(
            &mut driver,
            &driver_conn,
            "for _ = 1, 500 do vim.cmd('doautocmd WinEnter') end; return true",
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(420)).await;
    }
    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    assert!(
        status["data"]["captured"]["count"].as_u64().unwrap_or(0) <= 2000,
        "Rust timeline exceeded 2000 entries: {status}"
    );
    assert!(
        status["data"]["captured"]["evicted"]["total"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "Rust timeline should report evicted entries: {status}"
    );
    assert!(status["data"]["captured"]["bytes"].as_u64().unwrap_or(0) <= 4 * 1024 * 1024);

    // A cursor that would skip evicted records is refused with the available range.
    let stale = session
        .call_raw(
            "debug_session",
            json!({
                "action": "read",
                "session_id": session_id,
                "cursor": stale_cursor,
                "limit": 5
            }),
        )
        .await
        .unwrap_err();
    assert!(stale.contains("evicted"), "{stale}");
    assert!(
        stale.contains("available_from") || stale.contains("available"),
        "evicted error must include available range: {stale}"
    );

    // The oversized single record is bounded/truncated when present.
    let read = session
        .call(
            "debug_session",
            json!({
                "action": "read",
                "session_id": session_id,
                "filters": {"types": ["error"]},
                "limit": 100
            }),
        )
        .await?;
    assert!(serde_json::to_vec(&read)?.len() <= 64 * 1024);
    for record in read["data"]["events"].as_array().into_iter().flatten() {
        if let Some(message) = record["message"].as_str() {
            assert!(
                message.len() <= 2048,
                "error message not bounded: {}",
                message.len()
            );
        }
    }
    let summary_bytes = serde_json::to_vec(&read["data"]["summary"])?.len();
    assert!(
        summary_bytes <= 4096,
        "summary exceeded 4 KiB: {summary_bytes}"
    );
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn t04_pagination_upper_bound_filter_binding_and_around_event()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "paging")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, _handle) = start_capture(&mut session, &conn).await?;

    for index in 1..=5 {
        local_mark(&mut driver, &driver_conn, &format!("m{index}")).await?;
    }
    // Ensure the monitor has pulled all five marks.
    let ready = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": 0,
                "until": ["marker"],
                "timeout_ms": 1000
            }),
        )
        .await?;
    let _ = ready;
    // Pull any remaining target queue entries into the Rust timeline.
    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    assert!(
        status["data"]["captured"]["count"].as_u64().unwrap_or(0) >= 5,
        "{status}"
    );

    let page1 = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 2}),
        )
        .await?;
    let page1_seqs = record_seqs(&page1);
    assert_eq!(page1_seqs.len(), 2, "{page1}");
    let upper = page1["data"]["upper_seq"].as_u64().unwrap();
    let cursor1 = page1["data"]["next_cursor"].as_str().unwrap().to_string();

    // Append a new event after page 1; the old cursor must keep its upper bound.
    local_mark(&mut driver, &driver_conn, "late").await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let page2 = session
        .call(
            "debug_session",
            json!({
                "action": "read",
                "session_id": session_id,
                "cursor": cursor1,
                "limit": 2
            }),
        )
        .await?;
    let page2_seqs = record_seqs(&page2);
    assert_eq!(page2["data"]["upper_seq"], json!(upper), "{page2}");
    assert!(
        page2_seqs.iter().all(|seq| *seq <= upper),
        "{page2}: {page2_seqs:?}"
    );
    assert!(page2_seqs.iter().all(|seq| !page1_seqs.contains(seq)));
    assert!(page1_seqs.windows(2).all(|pair| pair[0] < pair[1]));

    let next = page2["data"]["next_cursor"].as_str().unwrap().to_string();
    let page3 = session
        .call(
            "debug_session",
            json!({
                "action": "read",
                "session_id": session_id,
                "cursor": next,
                "limit": 2
            }),
        )
        .await?;
    let all_seqs: Vec<u64> = page1_seqs
        .into_iter()
        .chain(page2_seqs)
        .chain(record_seqs(&page3))
        .collect();
    let mut sorted = all_seqs.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        all_seqs, sorted,
        "paged receive sequences must strictly advance"
    );
    assert_eq!(
        all_seqs.len(),
        5,
        "all five pre-bound events should page: {all_seqs:?}"
    );
    assert!(all_seqs.iter().all(|seq| *seq <= upper));

    // Same cursor under a different read filter is refused.
    let mismatch = session
        .call_raw(
            "debug_session",
            json!({
                "action": "read",
                "session_id": session_id,
                "cursor": cursor1,
                "limit": 2,
                "filters": {"types": ["error"]}
            }),
        )
        .await
        .unwrap_err();
    assert!(mismatch.contains("cursor_filter_mismatch"), "{mismatch}");

    // around_event returns bounded context including the target sequence.
    let target_seq = *all_seqs.get(2).unwrap();
    let around = session
        .call(
            "debug_session",
            json!({
                "action": "read",
                "session_id": session_id,
                "around_event": target_seq,
                "limit": 3
            }),
        )
        .await?;
    assert_eq!(around["data"]["around_event"], json!(target_seq));
    assert!(record_seqs(&around).contains(&target_seq), "{around}");
    assert!(record_seqs(&around).len() <= 3);
    // Limit is clamped to the page maximum.
    let clamped = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 500}),
        )
        .await?;
    assert_eq!(clamped["page"]["limit"], json!(100));
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn t05_error_and_marker_use_receive_order_without_causal_edges()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "order")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, _handle) = start_capture(&mut session, &conn).await?;

    // Error and marker happen together from different sources.
    exec_lua(
        &mut driver,
        &driver_conn,
        "vim.api.nvim_err_writeln('E301: simultaneous-error'); vim.cmd('NvimMcpDebugMark simultaneous-marker'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(180)).await;
    let first = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": 0,
                "until": ["error", "marker"],
                "timeout_ms": 2000
            }),
        )
        .await?;
    assert_eq!(first["data"]["matched"], json!(true), "{first}");
    let first_event = &first["data"]["event"];
    let first_type = first_event["type"].as_str().unwrap().to_string();
    assert!(first_type == "error" || first_type == "marker", "{first}");
    let first_seq = first_event["receive_seq"].as_u64().unwrap();

    let second = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": first_seq,
                "until": ["error", "marker"],
                "timeout_ms": 2000
            }),
        )
        .await?;
    assert_eq!(second["data"]["matched"], json!(true), "{second}");
    let second_event = &second["data"]["event"];
    let second_type = second_event["type"].as_str().unwrap().to_string();
    assert_ne!(
        first_type, second_type,
        "first and second wait must find the two distinct items"
    );
    let second_seq = second_event["receive_seq"].as_u64().unwrap();
    assert!(second_seq > first_seq);
    for event in [first_event, second_event] {
        assert!(
            event.get("caused_by").is_none() && event.get("causes").is_none(),
            "no automatic causal edge may be synthesized: {event}"
        );
    }
    let read = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 10}),
        )
        .await?;
    assert!(record_seqs(&read).contains(&first_seq));
    assert!(record_seqs(&read).contains(&second_seq));
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn t06_normal_stop_keeps_frozen_copy_readable_and_clear_refuses_reads()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "frozen")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, _handle) = start_capture(&mut session, &conn).await?;
    local_mark(&mut driver, &driver_conn, "frozen-mark").await?;
    tokio::time::sleep(Duration::from_millis(80)).await;

    let stopped = session
        .call(
            "debug_session",
            json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    assert_eq!(stopped["data"]["state"], json!("frozen"), "{stopped}");
    let read = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": session_id, "limit": 10}),
        )
        .await?;
    assert_eq!(read["data"]["state"], json!("frozen"), "{read}");
    assert!(
        read["data"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == json!("marker") && event["label"] == json!("frozen-mark")),
        "{read}"
    );
    assert!(read["data"]["retained_until"].as_str().is_some(), "{read}");

    let cleared = session
        .call(
            "debug_session",
            json!({"action": "clear", "session_id": session_id}),
        )
        .await?;
    assert_eq!(cleared["data"]["cleared"], json!(true), "{cleared}");
    let refused = session
        .call_raw(
            "debug_session",
            json!({"action": "read", "session_id": session_id}),
        )
        .await
        .unwrap_err();
    assert!(
        refused.contains("session_closed") || refused.contains("authorization_expired"),
        "{refused}"
    );
    // The MCP session itself remains usable and the target stays editable.
    let after = exec_lua(
        &mut driver,
        &driver_conn,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'STILL-EDITABLE'}); return vim.api.nvim_buf_get_lines(0, 0, 1, false)[1]",
    )
    .await?;
    assert_eq!(after, json!("STILL-EDITABLE"));
    session.close().await;
    driver.close().await;
    Ok(())
}
