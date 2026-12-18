//! U5 performance and overflow tests (L05).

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

async fn set_allow(
    session: &mut McpSession,
    connection_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    exec_lua(
        session,
        connection_id,
        "vim.g.nvim_mcp_ui_auto_decision = 'allow'; return true",
    )
    .await?;
    Ok(())
}

async fn start_capture(
    session: &mut McpSession,
    connection_id: &str,
    scopes: &[&str],
    allowlist: Option<Value>,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let mut request = json!({
        "action": "start",
        "connection_id": connection_id,
        "capture": scopes,
        "duration_ms": 120000,
    });
    if let Some(allowlist) = allowlist {
        request["filters"] = json!({"keymap_allowlist": allowlist});
    }
    let started = session.call("debug_session", request).await?;
    Ok((
        started["data"]["session_id"].as_str().unwrap().to_string(),
        started["data"]["handle_id"].as_str().unwrap().to_string(),
    ))
}

async fn start_calls_capture(
    session: &mut McpSession,
    connection_id: &str,
    fixture: &std::path::Path,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let started = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": connection_id,
                "capture": ["calls"],
                "duration_ms": 120000,
                "filters": {"calls": {"files": [fixture.display().to_string()]}}
            }),
        )
        .await?;
    assert_eq!(started["data"]["state"], json!("recording"), "{started}");
    Ok((
        started["data"]["session_id"].as_str().unwrap().to_string(),
        started["data"]["handle_id"].as_str().unwrap().to_string(),
    ))
}

async fn start_variables_capture(
    session: &mut McpSession,
    connection_id: &str,
    fixture: &std::path::Path,
    names: &[&str],
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let started = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": connection_id,
                "capture": ["variables"],
                "duration_ms": 120000,
                "filters": {
                    "variables": {
                        "files": [fixture.display().to_string()],
                        "names": names
                    }
                }
            }),
        )
        .await?;
    assert_eq!(started["data"]["state"], json!("recording"), "{started}");
    Ok((
        started["data"]["session_id"].as_str().unwrap().to_string(),
        started["data"]["handle_id"].as_str().unwrap().to_string(),
    ))
}

async fn stop_and_clear(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let stopped = session
        .call(
            "debug_session",
            json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    assert_eq!(
        stopped["data"]["cleanup"]["status"],
        json!("confirmed"),
        "{stopped}"
    );
    let cleared = session
        .call(
            "debug_session",
            json!({"action": "clear", "session_id": session_id}),
        )
        .await?;
    assert_eq!(cleared["data"]["state"], json!("closed"), "{cleared}");
    Ok(stopped)
}

fn rss_kib(pid: u32) -> Result<u64, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.trim().parse::<u64>()?)
}

fn cpu_percent(pid: u32) -> Result<f64, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("ps")
        .args(["-o", "%cpu=", "-p", &pid.to_string()])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.trim().parse::<f64>()?)
}

fn percentiles(samples: &mut [f64]) -> (f64, f64, f64) {
    samples.sort_by(|a, b| a.total_cmp(b));
    let p50 = samples[samples.len() / 2];
    let p95_index = ((samples.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len() - 1);
    let p95 = samples[p95_index];
    let max = *samples.last().unwrap();
    (p50, p95, max)
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    values[values.len() / 2]
}

async fn timed_round(
    session: &mut McpSession,
    connection_id: &str,
    action_code: &str,
    actions: usize,
) -> Result<(Vec<f64>, Value), Box<dyn std::error::Error>> {
    let mut samples = Vec::with_capacity(actions);
    let mut last = Value::Null;
    for _ in 0..actions {
        let started = Instant::now();
        let response = session
            .call(
                "exec_lua",
                json!({
                    "connection_id": connection_id,
                    "format": "json",
                    "code": action_code,
                }),
            )
            .await?;
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
        last = response;
    }
    Ok((samples, last))
}

#[tokio::test]
async fn l05_performance_matrix_baseline_capture_shortcut_and_idle()
-> Result<(), Box<dyn std::error::Error>> {
    const ROUNDS: usize = 5;
    const ACTIONS: usize = 1000;
    const WARMUP: usize = 100;
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "overhead")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;

    exec_lua(
        &mut session,
        &conn,
        "vim.g.l05_state = 0; local group = vim.api.nvim_create_augroup('l05_state', { clear = true }); vim.api.nvim_create_autocmd('WinEnter', { group = group, callback = function() vim.g.l05_state = vim.g.l05_state + 1 end }); vim.g.l05_keys = 0; vim.keymap.set('n', '<C-x>', function() vim.g.l05_keys = vim.g.l05_keys + 1 end, { buffer = true }); return true",
    )
    .await?;
    let event_action = "vim.cmd('doautocmd WinEnter'); return vim.g.l05_state";
    let key_action = "vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes('<C-x>', true, false, true), 'xt', false); return vim.g.l05_keys";

    let mcp_pid = session.pid().ok_or("missing MCP pid")?;
    let nvim_pid = target.child.id();

    // Warm up both input scripts before any measurement.
    timed_round(&mut session, &conn, event_action, WARMUP).await?;
    timed_round(&mut session, &conn, key_action, WARMUP).await?;
    exec_lua(
        &mut session,
        &conn,
        "vim.g.l05_state = 0; vim.g.l05_keys = 0; return true",
    )
    .await?;

    let mut baseline_event_rounds = Vec::new();
    let mut capture_event_rounds = Vec::new();
    let mut baseline_key_rounds = Vec::new();
    let mut capture_key_rounds = Vec::new();
    let mut report_rounds = Vec::new();

    for round in 0..ROUNDS {
        let capture_first = round % 2 == 1;
        if capture_first {
            let (session_id, _handle) =
                start_capture(&mut session, &conn, &["events", "errors", "ui"], None).await?;
            let (mut samples, last) =
                timed_round(&mut session, &conn, event_action, ACTIONS).await?;
            let (p50, p95, max) = percentiles(&mut samples);
            let status = session
                .call(
                    "debug_session",
                    json!({"action": "status", "session_id": session_id}),
                )
                .await?;
            let captured = &status["data"]["captured"];
            assert_eq!(captured["target_dropped"]["total"], json!(0), "{captured}");
            assert_eq!(captured["evicted"]["total"], json!(0), "{captured}");
            assert!(
                captured["count"].as_u64().unwrap_or(0) >= ACTIONS as u64,
                "{captured}"
            );
            let stopped = stop_and_clear(&mut session, &session_id).await?;
            let _ = stopped;
            report_rounds.push(json!({
                "kind": "events",
                "round": round,
                "p50_ms": p50,
                "p95_ms": p95,
                "max_ms": max,
                "mcp_cpu_percent": cpu_percent(mcp_pid)?,
                "mcp_rss_kib": rss_kib(mcp_pid)?,
                "nvim_cpu_percent": cpu_percent(nvim_pid)?,
                "nvim_rss_kib": rss_kib(nvim_pid)?,
                "target_dropped": captured["target_dropped"]["total"],
                "evicted": captured["evicted"]["total"],
                "observed_state": last["result"],
            }));
            capture_event_rounds.push(p95);
        }
        {
            let (mut samples, last) =
                timed_round(&mut session, &conn, event_action, ACTIONS).await?;
            let (p50, p95, max) = percentiles(&mut samples);
            report_rounds.push(json!({
                "kind": "baseline_events",
                "round": round,
                "p50_ms": p50,
                "p95_ms": p95,
                "max_ms": max,
                "mcp_cpu_percent": cpu_percent(mcp_pid)?,
                "mcp_rss_kib": rss_kib(mcp_pid)?,
                "nvim_cpu_percent": cpu_percent(nvim_pid)?,
                "nvim_rss_kib": rss_kib(nvim_pid)?,
                "target_dropped": 0,
                "evicted": 0,
                "observed_state": last["result"],
            }));
            baseline_event_rounds.push(p95);
        }
        if !capture_first {
            let (session_id, _handle) =
                start_capture(&mut session, &conn, &["events", "errors", "ui"], None).await?;
            let (mut samples, last) =
                timed_round(&mut session, &conn, event_action, ACTIONS).await?;
            let (p50, p95, max) = percentiles(&mut samples);
            let status = session
                .call(
                    "debug_session",
                    json!({"action": "status", "session_id": session_id}),
                )
                .await?;
            let captured = &status["data"]["captured"];
            if captured.is_null() {
                eprintln!("NULLSTATUS={status}");
            }
            assert_eq!(captured["target_dropped"]["total"], json!(0), "{captured}");
            assert_eq!(captured["evicted"]["total"], json!(0), "{captured}");
            assert!(
                captured["count"].as_u64().unwrap_or(0) >= ACTIONS as u64,
                "{captured}"
            );
            let stopped = stop_and_clear(&mut session, &session_id).await?;
            let _ = stopped;
            report_rounds.push(json!({
                "kind": "events",
                "round": round,
                "p50_ms": p50,
                "p95_ms": p95,
                "max_ms": max,
                "mcp_cpu_percent": cpu_percent(mcp_pid)?,
                "mcp_rss_kib": rss_kib(mcp_pid)?,
                "nvim_cpu_percent": cpu_percent(nvim_pid)?,
                "nvim_rss_kib": rss_kib(nvim_pid)?,
                "target_dropped": captured["target_dropped"]["total"],
                "evicted": captured["evicted"]["total"],
                "observed_state": last["result"],
            }));
            capture_event_rounds.push(p95);
        }

        // Authorized shortcut: feedkeys with an allowlisted normal-mode mapping.
        let key_capture_first = round % 2 == 1;
        let key_allow = Some(json!([{"lhs": "<C-x>", "action": "l05-shortcut"}]));
        if key_capture_first {
            let before = exec_lua(&mut session, &conn, "return vim.g.l05_keys").await?;
            let (session_id, _handle) =
                start_capture(&mut session, &conn, &["keys"], key_allow.clone()).await?;
            let (mut samples, last) = timed_round(&mut session, &conn, key_action, ACTIONS).await?;
            exec_lua(&mut session, &conn, "vim.wait(200); return true").await?;
            let (p50, p95, max) = percentiles(&mut samples);
            let status = session
                .call(
                    "debug_session",
                    json!({"action": "status", "session_id": session_id}),
                )
                .await?;
            let captured = &status["data"]["captured"];
            if captured.is_null() {
                eprintln!("NULLSTATUS={status}");
            }
            assert_eq!(captured["target_dropped"]["total"], json!(0), "{captured}");
            assert_eq!(captured["evicted"]["total"], json!(0), "{captured}");
            assert!(
                captured["count"].as_u64().unwrap_or(0) >= ACTIONS as u64,
                "{captured}"
            );
            stop_and_clear(&mut session, &session_id).await?;
            let after = exec_lua(&mut session, &conn, "return vim.g.l05_keys").await?;
            report_rounds.push(json!({
                "kind": "shortcut",
                "round": round,
                "p50_ms": p50,
                "p95_ms": p95,
                "max_ms": max,
                "mcp_cpu_percent": cpu_percent(mcp_pid)?,
                "mcp_rss_kib": rss_kib(mcp_pid)?,
                "nvim_cpu_percent": cpu_percent(nvim_pid)?,
                "nvim_rss_kib": rss_kib(nvim_pid)?,
                "target_dropped": captured["target_dropped"]["total"],
                "evicted": captured["evicted"]["total"],
                "observed_state": last["result"],
                "key_delta": after.as_u64().unwrap_or(0).saturating_sub(before.as_u64().unwrap_or(0)),
            }));
            capture_key_rounds.push(p95);
        }
        {
            let (mut samples, last) = timed_round(&mut session, &conn, key_action, ACTIONS).await?;
            let (p50, p95, max) = percentiles(&mut samples);
            report_rounds.push(json!({
                "kind": "baseline_shortcut",
                "round": round,
                "p50_ms": p50,
                "p95_ms": p95,
                "max_ms": max,
                "mcp_cpu_percent": cpu_percent(mcp_pid)?,
                "mcp_rss_kib": rss_kib(mcp_pid)?,
                "nvim_cpu_percent": cpu_percent(nvim_pid)?,
                "nvim_rss_kib": rss_kib(nvim_pid)?,
                "target_dropped": 0,
                "evicted": 0,
                "observed_state": last["result"],
            }));
            baseline_key_rounds.push(p95);
        }
        if !key_capture_first {
            let before = exec_lua(&mut session, &conn, "return vim.g.l05_keys").await?;
            let (session_id, _handle) =
                start_capture(&mut session, &conn, &["keys"], key_allow).await?;
            let (mut samples, last) = timed_round(&mut session, &conn, key_action, ACTIONS).await?;
            exec_lua(&mut session, &conn, "vim.wait(200); return true").await?;
            let (p50, p95, max) = percentiles(&mut samples);
            let status = session
                .call(
                    "debug_session",
                    json!({"action": "status", "session_id": session_id}),
                )
                .await?;
            let captured = &status["data"]["captured"];
            if captured.is_null() {
                eprintln!("NULLSTATUS={status}");
            }
            assert_eq!(captured["target_dropped"]["total"], json!(0), "{captured}");
            assert_eq!(captured["evicted"]["total"], json!(0), "{captured}");
            assert!(
                captured["count"].as_u64().unwrap_or(0) >= ACTIONS as u64,
                "{captured}"
            );
            stop_and_clear(&mut session, &session_id).await?;
            let after = exec_lua(&mut session, &conn, "return vim.g.l05_keys").await?;
            report_rounds.push(json!({
                "kind": "shortcut",
                "round": round,
                "p50_ms": p50,
                "p95_ms": p95,
                "max_ms": max,
                "mcp_cpu_percent": cpu_percent(mcp_pid)?,
                "mcp_rss_kib": rss_kib(mcp_pid)?,
                "nvim_cpu_percent": cpu_percent(nvim_pid)?,
                "nvim_rss_kib": rss_kib(nvim_pid)?,
                "target_dropped": captured["target_dropped"]["total"],
                "evicted": captured["evicted"]["total"],
                "observed_state": last["result"],
                "key_delta": after.as_u64().unwrap_or(0).saturating_sub(before.as_u64().unwrap_or(0)),
            }));
            capture_key_rounds.push(p95);
        }
    }

    // Idle rounds: capture everything for 500ms with no scripted actions.
    let mut idle_rounds = Vec::new();
    for round in 0..ROUNDS {
        let rss_before = rss_kib(mcp_pid)?;
        let nvim_before = rss_kib(nvim_pid)?;
        let (session_id, _handle) = start_capture(
            &mut session,
            &conn,
            &["events", "errors", "ui", "keys"],
            Some(json!([{"lhs": "<C-x>", "action": "l05-shortcut"}])),
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let status = session
            .call(
                "debug_session",
                json!({"action": "status", "session_id": session_id}),
            )
            .await?;
        let captured = &status["data"]["captured"];
        assert_eq!(captured["target_dropped"]["total"], json!(0), "{captured}");
        assert_eq!(captured["evicted"]["total"], json!(0), "{captured}");
        stop_and_clear(&mut session, &session_id).await?;
        idle_rounds.push(json!({
            "round": round,
            "mcp_rss_delta_kib": rss_kib(mcp_pid)?.saturating_sub(rss_before),
            "nvim_rss_delta_kib": rss_kib(nvim_pid)?.saturating_sub(nvim_before),
            "captured_count": captured["count"],
            "target_dropped": captured["target_dropped"]["total"],
            "evicted": captured["evicted"]["total"],
        }));
    }

    let event_deltas: Vec<f64> = capture_event_rounds
        .iter()
        .zip(baseline_event_rounds.iter())
        .map(|(on, off)| on - off)
        .collect();
    let event_p95_delta = median(event_deltas);
    let key_deltas: Vec<f64> = capture_key_rounds
        .iter()
        .zip(baseline_key_rounds.iter())
        .map(|(on, off)| on - off)
        .collect();
    let key_p95_delta = median(key_deltas);
    let summary = json!({
        "event_baseline_p95_ms": baseline_event_rounds,
        "event_capture_p95_ms": capture_event_rounds,
        "event_median_p95_delta_ms": event_p95_delta,
        "key_baseline_p95_ms": baseline_key_rounds,
        "key_capture_p95_ms": capture_key_rounds,
        "key_median_p95_delta_ms": key_p95_delta,
        "rounds": report_rounds,
        "idle_rounds": idle_rounds,
    });
    println!("U5_L05_LATENCY {}", serde_json::to_string(&summary)?);
    assert!(
        event_p95_delta <= 5.0,
        "event capture p95 delta {event_p95_delta:.3} ms exceeds 5 ms: {summary}"
    );
    assert!(
        key_p95_delta <= 5.0,
        "shortcut capture p95 delta {key_p95_delta:.3} ms exceeds 5 ms: {summary}"
    );
    Ok(())
}

#[tokio::test]
async fn l07_directed_call_tracing_latency_within_budget() -> Result<(), Box<dyn std::error::Error>>
{
    const ROUNDS: usize = 5;
    const ACTIONS: usize = 1000;
    const WARMUP: usize = 100;
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("call_perf.lua");
    let fixture_source = r#"local M = {}
function M.work()
    local value = 1
    return value
end
return M
"#;
    std::fs::write(&fixture, fixture_source)?;
    let target = start_target(dir.path(), "call_overhead")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.CALLS_PERF = M; return true",
            serde_json::to_string(&fixture.display().to_string())?
        ),
    )
    .await?;
    let action = "local value = _G.CALLS_PERF.work(); return value";
    let mcp_pid = session.pid().ok_or("missing MCP pid")?;
    let nvim_pid = target.child.id();

    timed_round(&mut session, &conn, action, WARMUP).await?;
    let (warm_session, _warm_handle) = start_calls_capture(&mut session, &conn, &fixture).await?;
    timed_round(&mut session, &conn, action, WARMUP).await?;
    stop_and_clear(&mut session, &warm_session).await?;

    let mut baseline_rounds = Vec::new();
    let mut capture_rounds = Vec::new();
    let mut report_rounds = Vec::new();
    for round in 0..ROUNDS {
        let (session_id, _handle) = start_calls_capture(&mut session, &conn, &fixture).await?;
        let (mut samples, last) = timed_round(&mut session, &conn, action, ACTIONS).await?;
        let (p50, p95, max) = percentiles(&mut samples);
        let status = session
            .call(
                "debug_session",
                json!({"action": "status", "session_id": session_id}),
            )
            .await?;
        let captured = &status["data"]["captured"];
        assert_eq!(captured["target_dropped"]["total"], json!(0), "{captured}");
        assert_eq!(captured["evicted"]["total"], json!(0), "{captured}");
        assert_eq!(
            captured["count"],
            json!(ACTIONS * 2),
            "each traced action must yield one enter and one return: {captured}"
        );
        let calls = &captured["coverage"]["calls"];
        assert_eq!(calls["stats"]["faults"], json!(0), "{captured}");
        assert!(
            calls["stats"]["calls"].as_u64().unwrap_or(0) >= ACTIONS as u64,
            "{captured}"
        );
        stop_and_clear(&mut session, &session_id).await?;
        report_rounds.push(json!({
            "kind": "calls",
            "round": round,
            "p50_ms": p50,
            "p95_ms": p95,
            "max_ms": max,
            "mcp_cpu_percent": cpu_percent(mcp_pid)?,
            "mcp_rss_kib": rss_kib(mcp_pid)?,
            "nvim_cpu_percent": cpu_percent(nvim_pid)?,
            "nvim_rss_kib": rss_kib(nvim_pid)?,
            "target_dropped": captured["target_dropped"]["total"],
            "evicted": captured["evicted"]["total"],
            "observed_state": last["result"],
        }));
        capture_rounds.push(p95);

        let (mut samples, last) = timed_round(&mut session, &conn, action, ACTIONS).await?;
        let (p50, p95, max) = percentiles(&mut samples);
        report_rounds.push(json!({
            "kind": "baseline_calls",
            "round": round,
            "p50_ms": p50,
            "p95_ms": p95,
            "max_ms": max,
            "mcp_cpu_percent": cpu_percent(mcp_pid)?,
            "mcp_rss_kib": rss_kib(mcp_pid)?,
            "nvim_cpu_percent": cpu_percent(nvim_pid)?,
            "nvim_rss_kib": rss_kib(nvim_pid)?,
            "target_dropped": 0,
            "evicted": 0,
            "observed_state": last["result"],
        }));
        baseline_rounds.push(p95);
    }
    let deltas: Vec<f64> = capture_rounds
        .iter()
        .zip(baseline_rounds.iter())
        .map(|(on, off)| on - off)
        .collect();
    let delta = median(deltas);
    let summary = json!({
        "baseline_p95_ms": baseline_rounds,
        "capture_p95_ms": capture_rounds,
        "median_p95_delta_ms": delta,
        "rounds": report_rounds,
    });
    println!("U7_L07_LATENCY {}", serde_json::to_string(&summary)?);
    assert!(
        delta <= 15.0,
        "call tracing p95 delta {delta:.3} ms exceeds 15 ms: {summary}"
    );
    Ok(())
}

#[tokio::test]
async fn l08_breakpoint_snapshot_edit_latency_within_budget()
-> Result<(), Box<dyn std::error::Error>> {
    const ROUNDS: usize = 20;
    const HITS: usize = 5;
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("bp_perf.lua");
    let fixture_source = r#"local M = {}
function M.hit(width)
    local value = width + 1 -- b08-hit-line
    return value
end
return M
"#;
    std::fs::write(&fixture, fixture_source)?;
    let hit_line = fixture_source
        .lines()
        .position(|line| line.contains("b08-hit-line"))
        .unwrap() as u64
        + 1;
    let target = start_target(dir.path(), "bp_overhead")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.BP_PERF = M; return true",
            serde_json::to_string(&fixture.display().to_string())?
        ),
    )
    .await?;
    let (session_id, _handle) =
        start_variables_capture(&mut session, &conn, &fixture, &["width", "value"]).await?;
    let mcp_pid = session.pid().ok_or("missing MCP pid")?;
    let nvim_pid = target.child.id();
    let trigger = "return _G.BP_PERF.hit(1)";
    let edit = "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'EDIT-OK'}); return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]";

    let mut hit_rounds = Vec::new();
    let mut baseline_rounds = Vec::new();
    let mut report_rounds = Vec::new();
    let mut all_hit_max = 0.0f64;
    for round in 0..ROUNDS {
        let mut baseline_samples = Vec::with_capacity(HITS);
        for _ in 0..HITS {
            let started = Instant::now();
            let value = exec_lua(&mut session, &conn, trigger).await?;
            let edited = exec_lua(&mut session, &conn, edit).await?;
            baseline_samples.push(started.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(value, json!(2));
            assert_eq!(edited, json!("EDIT-OK"));
        }
        let (b50, b95, bmax) = percentiles(&mut baseline_samples);
        let created = session
            .call(
                "debug_breakpoint",
                json!({
                    "action": "set",
                    "session_id": session_id,
                    "file": fixture.display().to_string(),
                    "line": hit_line,
                    "fields": ["width", "value"],
                    "max_hits": HITS
                }),
            )
            .await?;
        let breakpoint_id = created["data"]["breakpoint_id"]
            .as_str()
            .ok_or("breakpoint id missing")?
            .to_string();
        let mut hit_samples = Vec::with_capacity(HITS);
        for _ in 0..HITS {
            let started = Instant::now();
            let value = exec_lua(&mut session, &conn, trigger).await?;
            let edited = exec_lua(&mut session, &conn, edit).await?;
            let elapsed = started.elapsed().as_secs_f64() * 1000.0;
            hit_samples.push(elapsed);
            all_hit_max = all_hit_max.max(elapsed);
            assert_eq!(value, json!(2));
            assert_eq!(edited, json!("EDIT-OK"));
        }
        let (h50, h95, hmax) = percentiles(&mut hit_samples);
        let status = session
            .call(
                "debug_session",
                json!({"action": "status", "session_id": session_id}),
            )
            .await?;
        let captured = &status["data"]["captured"];
        assert_eq!(captured["target_dropped"]["total"], json!(0), "{captured}");
        assert_eq!(captured["evicted"]["total"], json!(0), "{captured}");
        let listed = session
            .call(
                "debug_breakpoint",
                json!({"action": "list", "session_id": session_id}),
            )
            .await?;
        let bp = listed["data"]["breakpoints"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["breakpoint_id"] == json!(breakpoint_id))
            })
            .cloned()
            .unwrap_or(Value::Null);
        assert_eq!(bp["hit_count"], json!(HITS), "{listed}");
        report_rounds.push(json!({
            "round": round,
            "baseline_p50_ms": b50,
            "baseline_p95_ms": b95,
            "baseline_max_ms": bmax,
            "hit_p50_ms": h50,
            "hit_p95_ms": h95,
            "hit_max_ms": hmax,
            "mcp_cpu_percent": cpu_percent(mcp_pid)?,
            "mcp_rss_kib": rss_kib(mcp_pid)?,
            "nvim_cpu_percent": cpu_percent(nvim_pid)?,
            "nvim_rss_kib": rss_kib(nvim_pid)?,
            "breakpoint_id": breakpoint_id,
        }));
        hit_rounds.push(h95);
        baseline_rounds.push(b95);
    }
    let deltas: Vec<f64> = hit_rounds
        .iter()
        .zip(baseline_rounds.iter())
        .map(|(hit, base)| hit - base)
        .collect();
    let delta = median(deltas);
    let summary = json!({
        "baseline_p95_ms": baseline_rounds,
        "hit_p95_ms": hit_rounds,
        "median_p95_delta_ms": delta,
        "all_hit_max_ms": all_hit_max,
        "rounds": report_rounds,
    });
    println!("U8_L08_LATENCY {}", serde_json::to_string(&summary)?);
    assert!(
        delta <= 30.0,
        "snapshot editable-latency p95 delta {delta:.3} ms exceeds 30 ms: {summary}"
    );
    assert!(
        all_hit_max <= 100.0,
        "a single hit-to-edit latency {all_hit_max:.3} ms exceeded 100 ms: {summary}"
    );
    stop_and_clear(&mut session, &session_id).await?;
    Ok(())
}

#[tokio::test]
async fn l05_overflow_accounting_for_sixty_seconds() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "overflow")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;

    let mcp_pid = session.pid().ok_or("missing MCP pid")?;
    let nvim_pid = target.child.id();
    let mcp_rss_before = rss_kib(mcp_pid)?;
    let nvim_rss_before = rss_kib(nvim_pid)?;
    let (session_id, _handle) =
        start_capture(&mut session, &conn, &["events", "errors"], None).await?;

    // Burst 600 events every 100ms: above the 512-entry target queue, so both
    // target drops and Rust timeline eviction must be accounted for.
    exec_lua(
        &mut session,
        &conn,
        "_G.__l05_overflow_ticks = 0; local timer = vim.uv.new_timer(); _G.__l05_overflow_timer = timer; timer:start(0, 100, vim.schedule_wrap(function() _G.__l05_overflow_ticks = _G.__l05_overflow_ticks + 1; for _ = 1, 600 do vim.cmd('doautocmd WinEnter') end end)); return true",
    )
    .await?;

    let started = Instant::now();
    let mut snapshots = Vec::new();
    while started.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let status = session
            .call(
                "debug_session",
                json!({"action": "status", "session_id": session_id}),
            )
            .await?;
        let captured = &status["data"]["captured"];
        snapshots.push(json!({
            "elapsed_ms": started.elapsed().as_millis(),
            "mcp_rss_kib": rss_kib(mcp_pid)?,
            "nvim_rss_kib": rss_kib(nvim_pid)?,
            "receive_seq": captured["receive_seq"],
            "count": captured["count"],
            "evicted": captured["evicted"],
            "target_dropped": captured["target_dropped"],
            "queue": captured["queue"],
        }));
    }

    exec_lua(
        &mut session,
        &conn,
        "if _G.__l05_overflow_timer then _G.__l05_overflow_timer:stop(); _G.__l05_overflow_timer:close(); _G.__l05_overflow_timer = nil end; return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    let captured = status["data"]["captured"].clone();
    let stopped = stop_and_clear(&mut session, &session_id).await?;
    let _ = stopped;

    let diagnostics = exec_lua(&mut session, &conn, "return 40 + 2").await?;
    assert_eq!(diagnostics, json!(42));

    let queue = captured["queue"].clone();
    let source_total = queue["source_total"].as_u64().unwrap_or(0);
    let retained = queue["count"].as_u64().unwrap_or(0);
    let consumed = queue["consumed_total"].as_u64().unwrap_or(0);
    let dropped = captured["target_dropped"]["total"].as_u64().unwrap_or(0);
    let queue_bytes = queue["bytes"].as_u64().unwrap_or(0);
    let max_entries = queue["max_entries"].as_u64().unwrap_or(0);
    let max_bytes = queue["max_bytes"].as_u64().unwrap_or(0);
    assert!(max_entries > 0 && max_entries <= 512, "{queue}");
    assert!(max_bytes > 0 && max_bytes <= 512 * 1024, "{queue}");
    assert!(retained <= max_entries, "{queue}");
    assert!(queue_bytes <= max_bytes, "{queue}");
    assert_eq!(
        source_total,
        retained + consumed + dropped,
        "target accounting mismatch: source={source_total} retained={retained} consumed={consumed} dropped={dropped} queue={queue}"
    );
    assert!(
        source_total > 100_000,
        "overflow load was too small: {captured}"
    );
    assert!(dropped > 0, "target queue did not overflow: {captured}");
    assert!(
        captured["evicted"]["total"].as_u64().unwrap_or(0) > 0,
        "Rust timeline did not overflow: {captured}"
    );
    let receive_seq = captured["receive_seq"].as_u64().unwrap_or(0);
    let timeline_count = captured["count"].as_u64().unwrap_or(0);
    let evicted = captured["evicted"]["total"].as_u64().unwrap_or(0);
    assert_eq!(
        receive_seq,
        timeline_count + evicted,
        "Rust timeline accounting mismatch: {captured}"
    );
    assert!(timeline_count <= 2000, "{captured}");

    let mcp_rss_after = rss_kib(mcp_pid)?;
    let nvim_rss_after = rss_kib(nvim_pid)?;
    let mcp_growth = mcp_rss_after.saturating_sub(mcp_rss_before);
    let nvim_growth = nvim_rss_after.saturating_sub(nvim_rss_before);
    assert!(
        mcp_growth <= 50 * 1024,
        "MCP RSS grew by {mcp_growth} KiB during overflow"
    );
    assert!(
        nvim_growth <= 50 * 1024,
        "Neovim RSS grew by {nvim_growth} KiB during overflow"
    );
    let summary = json!({
        "duration_ms": started.elapsed().as_millis(),
        "mcp_rss_before_kib": mcp_rss_before,
        "mcp_rss_after_kib": mcp_rss_after,
        "nvim_rss_before_kib": nvim_rss_before,
        "nvim_rss_after_kib": nvim_rss_after,
        "target_source_total": source_total,
        "target_retained": retained,
        "target_consumed": consumed,
        "target_dropped": dropped,
        "target_queue_bytes": queue_bytes,
        "target_max_entries": max_entries,
        "target_max_bytes": max_bytes,
        "timeline_receive_seq": receive_seq,
        "timeline_count": timeline_count,
        "timeline_evicted": evicted,
        "snapshots": snapshots,
        "final_captured": captured,
    });
    println!("U5_L05_OVERFLOW {}", serde_json::to_string(&summary)?);
    Ok(())
}
