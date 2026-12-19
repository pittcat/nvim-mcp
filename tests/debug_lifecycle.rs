//! U5 lifecycle and cleanup tests (L01–L04).
//! Every case uses disposable targets and an independent observer connection.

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
    scopes: &[&str],
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let started = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": connection_id,
                "capture": scopes,
                "duration_ms": 60000,
                "filters": {"keymap_allowlist": [{"lhs": "<C-x>", "action": "lifecycle-mapping"}]}
            }),
        )
        .await?;
    Ok((
        started["data"]["session_id"].as_str().unwrap().to_string(),
        started["data"]["handle_id"].as_str().unwrap().to_string(),
    ))
}

fn response_error_text(response: &Value) -> String {
    if let Some(error) = response.get("error") {
        return error.to_string();
    }
    response
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

async fn setup_user_baseline(
    driver: &mut McpSession,
    connection_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    exec_lua(
        driver,
        connection_id,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'BASELINE', 'KEEP'}); vim.bo.modified = true; local group = vim.api.nvim_create_augroup('user_keep', { clear = true }); vim.api.nvim_create_autocmd('User', { group = group, pattern = 'UserKeep', callback = function() vim.g.user_keep_hits = (vim.g.user_keep_hits or 0) + 1 end }); vim.g.user_keep_hits = 0; _G.__nvim_mcp_user_hook = function() end; debug.sethook(_G.__nvim_mcp_user_hook, 'r', 0); return true",
    )
    .await?;
    Ok(())
}

async fn resource_probe(
    observer: &mut McpSession,
    connection_id: &str,
    handle_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    exec_lua(
        observer,
        connection_id,
        &format!(
            r#"
            local ok_ui, ui = pcall(require, 'nvim-mcp.ui')
            local ok_rec, rec = pcall(require, 'nvim-mcp.recorder')
            local snap = {{ state = 'absent', entries = {{}} }}
            if ok_rec and type(rec) == 'table' then
                snap = rec.snapshot('{handle_id}')
            end
            local on_key_count = -1
            if type(vim.on_key) == 'function' then
                local count = vim.on_key()
                if type(count) == 'number' then on_key_count = count end
            end
            local group_exists = false
            if '{handle_id}' ~= '' then
                group_exists = pcall(vim.api.nvim_get_autocmds, {{ group = 'nvim_mcp_capture_{handle_id}' }})
            end
            local hook_user = false
            if _G.__nvim_mcp_user_hook ~= nil then
                local hook = debug.gethook()
                hook_user = rawequal(hook, _G.__nvim_mcp_user_hook)
            end
            return {{
                capture_active = ok_ui and ui._capture_owner ~= nil or false,
                owner_handle = ok_ui and ui._capture_owner and ui._capture_owner.handle_id or vim.NIL,
                recorder_state = snap.state or 'absent',
                recorder_retained = #(snap.entries or {{}}),
                on_key_count = on_key_count,
                ui_count = #vim.api.nvim_list_uis(),
                winnew_autocmds = #vim.api.nvim_get_autocmds({{ event = 'WinNew' }}),
                group_exists = group_exists,
                columns = vim.o.columns,
                lines = vim.o.lines,
                buffer_lines = vim.api.nvim_buf_get_lines(0, 0, -1, false),
                modified = vim.bo.modified,
                user_group_events = #vim.api.nvim_get_autocmds({{ group = 'user_keep' }}),
                user_hook_preserved = hook_user,
            }}
            "#
        ),
    )
    .await
}

fn resources_clean(probe: &Value, baseline: &Value) -> bool {
    probe["capture_active"] == json!(false)
        && probe["recorder_state"] == json!("absent")
        && probe["on_key_count"] == baseline["on_key_count"]
        && probe["ui_count"] == baseline["ui_count"]
        && probe["winnew_autocmds"] == baseline["winnew_autocmds"]
        && probe["group_exists"] == json!(false)
        && probe["columns"] == baseline["columns"]
        && probe["lines"] == baseline["lines"]
        && probe["buffer_lines"] == baseline["buffer_lines"]
        && probe["modified"] == baseline["modified"]
        && probe["user_group_events"] == baseline["user_group_events"]
        && probe["user_hook_preserved"] == baseline["user_hook_preserved"]
}

#[tokio::test]
async fn l01_revocation_during_wait_and_frozen_reads_returns_no_evidence()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "revoke")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;

    // Revoke while a wait is pending: wake within one second, no cached data.
    let (session_id, _handle) =
        start_capture(&mut session, &conn, &["events", "errors", "keys", "ui"]).await?;
    exec_lua(
        &mut driver,
        &driver_conn,
        "vim.cmd('NvimMcpDebugMark secret-before-revoke'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let wait_id = session
        .send_call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": 0,
                "until": ["hit"],
                "timeout_ms": 5000
            }),
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let revoke_call = driver
        .send_call(
            "exec_lua",
            json!({
                "connection_id": driver_conn,
                "code": "vim.cmd('NvimMcpDebugRevoke'); return true"
            }),
        )
        .await?;
    let started = Instant::now();
    let responses =
        tokio::time::timeout(Duration::from_secs(2), session.read_responses(&[wait_id])).await??;
    let revoked_response = responses.get(&wait_id).unwrap();
    let revoked_text = response_error_text(revoked_response);
    assert!(
        revoked_text.contains("authorization_revoked"),
        "wait after revoke should report authorization_revoked: {revoked_response}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "wait wake after revoke took {:?}",
        started.elapsed()
    );
    assert!(
        !serde_json::to_string(revoked_response)?.contains("secret-before-revoke"),
        "revoked wait response leaked cached evidence: {revoked_response}"
    );
    let _ = driver.read_responses(&[revoke_call]).await?;
    let read_after_revoke = session
        .call_raw(
            "debug_session",
            json!({"action": "read", "session_id": session_id}),
        )
        .await
        .unwrap_err();
    assert!(
        read_after_revoke.contains("authorization_revoked")
            || read_after_revoke.contains("authorization_invalidated"),
        "{read_after_revoke}"
    );
    assert!(!read_after_revoke.contains("secret-before-revoke"));

    // Revoke while frozen data is being paged/read: the frozen copy is cleared.
    let (frozen_session, _frozen_handle) =
        start_capture(&mut session, &conn, &["events", "errors"]).await?;
    exec_lua(
        &mut driver,
        &driver_conn,
        "vim.cmd('NvimMcpDebugMark frozen-secret-label'); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(140)).await;
    let stopped = session
        .call(
            "debug_session",
            json!({"action": "stop", "session_id": frozen_session}),
        )
        .await?;
    assert_eq!(stopped["data"]["state"], json!("frozen"), "{stopped}");
    let page = session
        .call(
            "debug_session",
            json!({"action": "read", "session_id": frozen_session, "limit": 1}),
        )
        .await?;
    let cursor = page["data"]["next_cursor"].as_str().map(str::to_string);
    // User revokes the frozen copy after it was stopped.
    exec_lua(
        &mut driver,
        &driver_conn,
        "vim.cmd('NvimMcpDebugRevoke'); return true",
    )
    .await?;
    let started = Instant::now();
    let frozen_read = match cursor {
        Some(cursor) => {
            session
                .call_raw(
                    "debug_session",
                    json!({
                        "action": "read",
                        "session_id": frozen_session,
                        "cursor": cursor,
                        "limit": 1
                    }),
                )
                .await
        }
        None => {
            session
                .call_raw(
                    "debug_session",
                    json!({"action": "read", "session_id": frozen_session, "limit": 1}),
                )
                .await
        }
    };
    let error = frozen_read.expect_err("frozen read after revoke must fail");
    assert!(
        error.contains("authorization_revoked") || error.contains("authorization_invalidated"),
        "{error}"
    );
    assert!(!error.contains("frozen-secret-label"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(1));
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn l02_graceful_exit_replacement_disconnect_and_force_kill_clean_target()
-> Result<(), Box<dyn std::error::Error>> {
    let modes = [
        "graceful_exit",
        "connection_replaced",
        "disconnect",
        "force_kill",
    ];
    for mode in modes {
        let dir = tempfile::tempdir()?;
        let target = start_target(dir.path(), mode)?;
        let mut observer = McpSession::start().await?;
        let observer_conn = connect(&mut observer, &target).await?;
        setup_user_baseline(&mut observer, &observer_conn).await?;
        let baseline = resource_probe(&mut observer, &observer_conn, "").await?;
        assert_eq!(baseline["user_hook_preserved"], json!(true), "{baseline}");

        let mut main = Some(McpSession::start().await?);
        let conn = {
            let session = main.as_mut().unwrap();
            let conn = connect(session, &target).await?;
            set_allow(session, &conn).await?;
            conn
        };
        let (_session_id, handle) = {
            let session = main.as_mut().unwrap();
            start_capture(session, &conn, &["events", "errors", "keys", "ui"]).await?
        };
        let active = resource_probe(&mut observer, &observer_conn, &handle).await?;
        assert_eq!(active["capture_active"], json!(true), "{mode}: {active}");
        assert_eq!(
            active["recorder_state"],
            json!("active"),
            "{mode}: {active}"
        );
        assert!(
            active["on_key_count"].as_i64().unwrap_or(0)
                > baseline["on_key_count"].as_i64().unwrap_or(0),
            "{mode}: {active}"
        );
        assert!(
            active["ui_count"].as_i64().unwrap_or(0) > baseline["ui_count"].as_i64().unwrap_or(0),
            "{mode}: {active}"
        );
        assert!(
            active["winnew_autocmds"].as_i64().unwrap_or(0)
                > baseline["winnew_autocmds"].as_i64().unwrap_or(0),
            "{mode}: {active}"
        );
        assert_eq!(active["group_exists"], json!(true), "{mode}: {active}");

        let deadline_ms = match mode {
            "force_kill" => 12_000u64,
            _ => 3_000u64,
        };
        let started = Instant::now();
        match mode {
            "graceful_exit" => {
                let status = main.take().unwrap().close_stdin_and_wait().await?;
                assert!(status.success(), "graceful server exit failed: {status}");
            }
            "connection_replaced" => {
                main.as_mut()
                    .unwrap()
                    .call("connect", json!({"target": target.socket}))
                    .await?;
            }
            "disconnect" => {
                main.as_mut()
                    .unwrap()
                    .call("disconnect", json!({"connection_id": conn}))
                    .await?;
            }
            "force_kill" => {
                main.take().unwrap().force_kill().await;
            }
            other => unreachable!("unknown mode {other}"),
        }
        let deadline = Instant::now() + Duration::from_millis(deadline_ms);
        let probe = loop {
            let current = resource_probe(&mut observer, &observer_conn, &handle).await?;
            if resources_clean(&current, &baseline) || Instant::now() >= deadline {
                break current;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert!(
            resources_clean(&probe, &baseline),
            "{mode}: target resources were not released within {deadline_ms} ms: {probe}; baseline={baseline}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(deadline_ms + 1000),
            "{mode}: cleanup took {:?}",
            started.elapsed()
        );
        if let Some(main) = main {
            main.close().await;
        }
        observer.close().await;
    }
    Ok(())
}

fn rss_kib(pid: u32) -> Result<u64, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.trim().parse::<u64>()?)
}

async fn sample_rss(pid: u32) -> Result<u64, Box<dyn std::error::Error>> {
    let mut samples = Vec::new();
    for _ in 0..3 {
        samples.push(rss_kib(pid)?);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    samples.sort_unstable();
    Ok(samples[samples.len() / 2])
}

#[tokio::test]
async fn l03_hundred_start_stop_cycles_leave_no_resources_or_rss_growth()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "cycles")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    setup_user_baseline(&mut driver, &driver_conn).await?;
    let baseline = resource_probe(&mut driver, &driver_conn, "").await?;
    assert_eq!(baseline["user_hook_preserved"], json!(true), "{baseline}");
    set_allow(&mut session, &conn).await?;

    let mcp_pid = session.pid().ok_or("missing MCP pid")?;
    let nvim_pid = target.child.id();
    // Warm up ten cycles before sampling static RSS.
    for _ in 0..10 {
        let (session_id, _handle) =
            start_capture(&mut session, &conn, &["events", "errors", "keys", "ui"]).await?;
        let stopped = session
            .call(
                "debug_session",
                json!({"action": "stop", "session_id": session_id}),
            )
            .await?;
        assert_eq!(stopped["data"]["cleanup"]["status"], json!("confirmed"));
        session
            .call(
                "debug_session",
                json!({"action": "clear", "session_id": session_id}),
            )
            .await?;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mcp_before = sample_rss(mcp_pid).await?;
    let nvim_before = sample_rss(nvim_pid).await?;

    for cycle in 0..100 {
        let (session_id, _handle) =
            start_capture(&mut session, &conn, &["events", "errors", "keys", "ui"]).await?;
        let stopped = session
            .call(
                "debug_session",
                json!({"action": "stop", "session_id": session_id}),
            )
            .await?;
        assert_eq!(
            stopped["data"]["cleanup"]["status"],
            json!("confirmed"),
            "cycle {cycle}: {stopped}"
        );
        session
            .call(
                "debug_session",
                json!({"action": "clear", "session_id": session_id}),
            )
            .await?;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mcp_after = sample_rss(mcp_pid).await?;
    let nvim_after = sample_rss(nvim_pid).await?;
    let final_probe = resource_probe(&mut driver, &driver_conn, "").await?;
    assert!(
        resources_clean(&final_probe, &baseline),
        "resources remained after 100 cycles: {final_probe}; baseline={baseline}"
    );
    let mcp_growth = mcp_after.saturating_sub(mcp_before);
    let nvim_growth = nvim_after.saturating_sub(nvim_before);
    let limit_kib = 10 * 1024;
    assert!(
        mcp_growth <= limit_kib,
        "MCP RSS grew by {mcp_growth} KiB (before {mcp_before}, after {mcp_after})"
    );
    assert!(
        nvim_growth <= limit_kib,
        "Neovim RSS grew by {nvim_growth} KiB (before {nvim_before}, after {nvim_after})"
    );
    println!(
        "U5_L03 {}",
        json!({
            "cycles": 100,
            "mcp_rss_before_kib": mcp_before,
            "mcp_rss_after_kib": mcp_after,
            "nvim_rss_before_kib": nvim_before,
            "nvim_rss_after_kib": nvim_after,
            "final_resources": final_probe,
        })
    );
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn l04_delayed_cleanup_is_pending_and_late_receipt_does_not_change_new_session()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "delayed")?;
    let mut session = McpSession::start().await?;
    let mut driver = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let driver_conn = connect(&mut driver, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (first_session, _first_handle) =
        start_capture(&mut session, &conn, &["events", "errors"]).await?;

    // Delay the target release beyond the 1-second cleanup receipt timeout.
    exec_lua(
        &mut driver,
        &driver_conn,
        "vim.g.nvim_mcp_capture_delay_release_ms = 1300; return true",
    )
    .await?;
    let started = Instant::now();
    let stopped = session
        .call(
            "debug_session",
            json!({"action": "stop", "session_id": first_session}),
        )
        .await?;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900) && elapsed < Duration::from_millis(2500),
        "stop did not wait for the bounded cleanup timeout: {elapsed:?}"
    );
    let cleanup = &stopped["data"]["cleanup"];
    assert_eq!(cleanup["status"], json!("pending"), "{stopped}");
    assert_eq!(cleanup["target_released"], json!(false), "{stopped}");
    let warnings = stopped["warnings"].as_array().cloned().unwrap_or_default();
    assert!(
        warnings.iter().any(|warning| warning
            .as_str()
            .unwrap_or_default()
            .contains("not reported as confirmed")),
        "pending cleanup warning missing: {stopped}"
    );

    // Wait for the deliberately delayed target call to finish and clear the
    // fault, then start a new session on the same target.
    exec_lua(
        &mut driver,
        &driver_conn,
        "vim.g.nvim_mcp_capture_delay_release_ms = nil; return true",
    )
    .await?;
    let (second_session, second_handle) =
        start_capture(&mut session, &conn, &["events", "errors"]).await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": second_session}),
        )
        .await?;
    assert_eq!(status["data"]["state"], json!("recording"), "{status}");
    let target_status = exec_lua(
        &mut driver,
        &driver_conn,
        &format!(
            "local ui = require('nvim-mcp.ui'); local s = ui.capture_status('{second_handle}'); return {{ state = s.state, handle = s.owner and s.owner.handle_id or vim.NIL, found = s.found }}"
        ),
    )
    .await?;
    assert_eq!(target_status["found"], json!(true), "{target_status}");
    assert_eq!(target_status["state"], json!("active"), "{target_status}");
    assert_eq!(
        target_status["handle"],
        json!(second_handle),
        "{target_status}"
    );

    // The old session still reports pending cleanup (a late receipt is never
    // retroactively reported as a confirmed success that could mask a failure).
    let old_status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": first_session}),
        )
        .await?;
    assert_eq!(
        old_status["data"]["cleanup"]["status"],
        json!("pending"),
        "{old_status}"
    );
    session.close().await;
    driver.close().await;
    Ok(())
}

#[tokio::test]
async fn l05_local_stop_after_lost_mcp_destroys_target_queue_by_read_deadline()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "lost-local-stop")?;
    let mut observer = McpSession::start().await?;
    let observer_conn = connect(&mut observer, &target).await?;
    setup_user_baseline(&mut observer, &observer_conn).await?;
    let mut main = McpSession::start().await?;
    let conn = connect(&mut main, &target).await?;
    set_allow(&mut main, &conn).await?;
    let (_session_id, handle) = start_capture(&mut main, &conn, &["events", "errors"]).await?;
    let before = resource_probe(&mut observer, &observer_conn, &handle).await?;
    assert_eq!(before["recorder_state"], json!("active"), "{before}");

    // The MCP server disappears without releasing its target-side owner. The
    // marker is inserted while the target lease is still active, then local
    // stop freezes the queue with evidence that must survive the read window
    // until the target's own retention timer destroys it.
    main.force_kill().await;
    let marked = exec_lua(
        &mut observer,
        &observer_conn,
        "local ui = require('nvim-mcp.ui'); return ui.capture_mark('l05-marker').marked",
    )
    .await?;
    assert_eq!(marked, json!(true));
    let stopped = exec_lua(
        &mut observer,
        &observer_conn,
        "local ui = require('nvim-mcp.ui'); return ui.capture_local_stop().stopped",
    )
    .await?;
    assert_eq!(stopped, json!(true));
    let retained = resource_probe(&mut observer, &observer_conn, &handle).await?;
    assert_eq!(retained["recorder_state"], json!("stopped"), "{retained}");
    assert!(
        retained["recorder_retained"].as_u64().unwrap_or(0) >= 1,
        "frozen target queue was discarded before the read window: {retained}"
    );

    // Local stop starts an independent retention timer; by the read deadline
    // the queue must be gone even though no MCP client can send a release.
    let started = Instant::now();
    let deadline = started + Duration::from_secs(66);
    let final_probe = loop {
        let probe = resource_probe(&mut observer, &observer_conn, &handle).await?;
        if probe["recorder_state"] == json!("absent") {
            break probe;
        }
        if Instant::now() >= deadline {
            break probe;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    let elapsed = started.elapsed();
    assert_eq!(
        final_probe["recorder_state"],
        json!("absent"),
        "local stop retained target queue beyond read deadline: {final_probe}"
    );
    assert_eq!(final_probe["capture_active"], json!(false), "{final_probe}");
    assert!(
        elapsed >= Duration::from_secs(55) && elapsed <= Duration::from_secs(66),
        "target queue retention ended at unexpected time: {elapsed:?}"
    );
    println!(
        "U5_L05 {}",
        json!({
            "elapsed_ms": elapsed.as_millis() as u64,
            "retained_after_stop": retained,
            "final": final_probe,
        })
    );
    observer.close().await;
    Ok(())
}
