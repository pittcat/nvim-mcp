//! U1 session ownership and consent checks (S01–S05).
//! Every target is an isolated Neovim process started for this test only.

mod common;

use std::process::{Child, Stdio};
use std::time::Duration;

use common::{McpSession, find_binary};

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

fn spawn_nvim(
    socket: &str,
    cwd: &std::path::Path,
    with_plugin: bool,
) -> Result<Target, Box<dyn std::error::Error>> {
    let repo = env!("CARGO_MANIFEST_DIR");
    let mut args: Vec<String> = vec![
        "--headless".into(),
        "-n".into(),
        "-i".into(),
        "NONE".into(),
        "-u".into(),
        "NONE".into(),
        "--listen".into(),
        socket.to_string(),
    ];
    if with_plugin {
        args.push("--cmd".into());
        args.push(format!("lua vim.opt.rtp:append('{repo}')"));
    }
    let child = std::process::Command::new(find_binary("nvim"))
        .args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = std::time::Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(socket).is_ok() {
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            return Err(format!("work nvim did not listen on {socket}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(Target {
        child,
        socket: socket.to_string(),
    })
}

/// Start one isolated target in the given directory.
fn start_target(
    dir: &std::path::Path,
    name: &str,
    with_plugin: bool,
) -> Result<Target, Box<dyn std::error::Error>> {
    let socket = dir.join(format!("{name}.sock"));
    spawn_nvim(&socket.display().to_string(), dir, with_plugin)
}

async fn connect(
    session: &mut McpSession,
    target: &Target,
) -> Result<String, Box<dyn std::error::Error>> {
    let connected = session
        .call("connect", serde_json::json!({"target": target.socket}))
        .await?;
    Ok(connected["connection_id"].as_str().unwrap().to_string())
}

async fn set_decision(
    session: &mut McpSession,
    connection_id: &str,
    decision: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let code = match decision {
        "clear" => "vim.g.nvim_mcp_ui_auto_decision = nil; return true".to_string(),
        value => format!("vim.g.nvim_mcp_ui_auto_decision = '{value}'; return true"),
    };
    session
        .call(
            "exec_lua",
            serde_json::json!({"connection_id": connection_id, "code": code}),
        )
        .await?;
    Ok(())
}

async fn target_status(
    session: &mut McpSession,
    connection_id: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let response = session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": connection_id,
                "format": "json",
                "code": "local ok, ui = pcall(require, 'nvim-mcp.ui'); if not ok then return 'plugin_missing' end; return ui.debug_status_text()"
            }),
        )
        .await?;
    Ok(response["result"].as_str().unwrap_or_default().to_string())
}

#[tokio::test]
async fn s01_ambiguous_same_directory_targets_get_no_collector()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let a = start_target(dir.path(), "a", true)?;
    let b = start_target(dir.path(), "b", true)?;
    let mut session = McpSession::start().await?;
    let a_conn = connect(&mut session, &a).await?;
    let b_conn = connect(&mut session, &b).await?;

    let error = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "capture": ["events", "errors"]}),
        )
        .await
        .unwrap_err();
    assert!(
        error.contains("ambiguous") || error.contains("target_ambiguous"),
        "{error}"
    );

    for conn in [&a_conn, &b_conn] {
        let status = target_status(&mut session, conn).await?;
        assert!(status.contains("capture: none"), "{status}");
    }
    // Selecting one connection explicitly works without touching the other.
    set_decision(&mut session, &a_conn, "allow").await?;
    let started = session
        .call(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": a_conn, "capture": ["events", "errors"]}),
        )
        .await?;
    assert_eq!(started["data"]["state"], serde_json::json!("recording"));
    assert!(
        target_status(&mut session, &a_conn)
            .await?
            .contains("capture: active")
    );
    assert!(
        target_status(&mut session, &b_conn)
            .await?
            .contains("capture: none")
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn s02_minimal_scopes_are_scoped_to_the_target() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let a = start_target(dir.path(), "a", true)?;
    let b = start_target(dir.path(), "b", true)?;
    let mut session = McpSession::start().await?;
    let a_conn = connect(&mut session, &a).await?;
    let b_conn = connect(&mut session, &b).await?;
    set_decision(&mut session, &a_conn, "allow").await?;
    set_decision(&mut session, &b_conn, "allow").await?;

    let started = session
        .call(
            "debug_session",
            serde_json::json!({
                "action": "start",
                "connection_id": a_conn,
                "capture": ["events", "errors"],
                "duration_ms": 60000
            }),
        )
        .await?;
    let data = &started["data"];
    let session_id = data["session_id"].as_str().unwrap().to_string();
    let handle_id = data["handle_id"].as_str().unwrap().to_string();
    assert_eq!(data["state"], serde_json::json!("recording"));
    assert_eq!(data["scopes"], serde_json::json!(["errors", "events"]));
    assert_eq!(data["target"]["connection_id"], serde_json::json!(a_conn));
    assert_eq!(data["read_grace_ms"], serde_json::json!(60000));
    assert_eq!(data["capabilities"]["calls"], serde_json::json!(true));
    assert_eq!(data["capabilities"]["variables"], serde_json::json!(true));
    assert_eq!(data["capabilities"]["pause"], serde_json::json!(false));
    assert_eq!(data["duration_ms"], serde_json::json!(60000));
    assert!(data["expires_at"].as_str().is_some());
    assert_eq!(data["cleanup"], serde_json::Value::Null);

    let a_status = target_status(&mut session, &a_conn).await?;
    assert!(a_status.contains("capture: active"), "{a_status}");
    assert!(
        a_status.contains(&format!("handle_id: {handle_id}")),
        "{a_status}"
    );
    assert!(a_status.contains("scopes: errors,events"), "{a_status}");
    assert!(
        target_status(&mut session, &b_conn)
            .await?
            .contains("capture: none")
    );

    // Variable access was not granted by the minimal scopes: requesting the
    // P1 variables scope without an explicit file/name allowlist is refused.
    let unsupported = session
        .call_raw(
            "debug_session",
            serde_json::json!({
                "action": "start",
                "connection_id": b_conn,
                "capture": ["variables"]
            }),
        )
        .await
        .unwrap_err();
    assert!(
        unsupported.contains("invalid_params") && unsupported.contains("variables"),
        "{unsupported}"
    );
    assert!(
        target_status(&mut session, &b_conn)
            .await?
            .contains("capture: none")
    );

    // A second collector on the same target is refused as busy.
    let busy = session
        .call_raw(
            "debug_session",
            serde_json::json!({
                "action": "start",
                "connection_id": a_conn,
                "capture": ["events", "errors"]
            }),
        )
        .await
        .unwrap_err();
    assert!(
        busy.contains("busy") || busy.contains("capture_busy"),
        "{busy}"
    );
    assert!(
        target_status(&mut session, &b_conn)
            .await?
            .contains("capture: none")
    );

    let status = session
        .call(
            "debug_session",
            serde_json::json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    assert_eq!(status["data"]["state"], serde_json::json!("recording"));

    let stopped = session
        .call(
            "debug_session",
            serde_json::json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    assert_eq!(stopped["data"]["state"], serde_json::json!("frozen"));
    assert_eq!(stopped["data"]["stopped"], serde_json::json!(true));
    assert_eq!(stopped["data"]["already_stopped"], serde_json::json!(false));
    assert_eq!(
        stopped["data"]["cleanup"]["status"],
        serde_json::json!("confirmed"),
        "{stopped}"
    );
    assert_eq!(
        stopped["data"]["cleanup"]["target_released"],
        serde_json::json!(true)
    );
    assert!(
        target_status(&mut session, &a_conn)
            .await?
            .contains("capture: none")
    );
    assert_eq!(
        stopped["data"]["cleanup"]["target_preserved"],
        serde_json::json!(true)
    );

    // Stop is idempotent.
    let stopped_again = session
        .call(
            "debug_session",
            serde_json::json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    assert_eq!(stopped_again["data"]["state"], serde_json::json!("frozen"));
    assert_eq!(
        stopped_again["data"]["already_stopped"],
        serde_json::json!(true)
    );
    assert_eq!(
        stopped_again["data"]["cleanup"]["status"],
        serde_json::json!("confirmed")
    );

    // Clear is irreversible and idempotent in its own reporting.
    let cleared = session
        .call(
            "debug_session",
            serde_json::json!({"action": "clear", "session_id": session_id}),
        )
        .await?;
    assert_eq!(cleared["data"]["cleared"], serde_json::json!(true));
    assert_eq!(cleared["data"]["state"], serde_json::json!("closed"));
    let cleared_again = session
        .call(
            "debug_session",
            serde_json::json!({"action": "clear", "session_id": session_id}),
        )
        .await?;
    assert_eq!(cleared_again["data"]["cleared"], serde_json::json!(false));
    assert_eq!(
        cleared_again["data"]["already_cleared"],
        serde_json::json!(true)
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn s03_refusals_are_distinguishable_and_leave_no_session()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "work", true)?;
    let missing = start_target(dir.path(), "missing", false)?;
    let old = start_target(dir.path(), "old", true)?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    let missing_conn = connect(&mut session, &missing).await?;
    let old_conn = connect(&mut session, &old).await?;

    // Explicit denial.
    set_decision(&mut session, &conn, "deny").await?;
    let denied = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events", "errors"]}),
        )
        .await
        .unwrap_err();
    assert!(denied.contains("authorization_denied"), "{denied}");
    let deny_status = target_status(&mut session, &conn).await?;
    assert!(deny_status.contains("capture: none"), "{deny_status}");

    // Approval timeout.
    set_decision(&mut session, &conn, "pending").await?;
    let timeout = session
        .call_raw(
            "debug_session",
            serde_json::json!({
                "action": "start",
                "connection_id": conn,
                "capture": ["events", "errors"],
                "approval_timeout_ms": 150
            }),
        )
        .await
        .unwrap_err();
    assert!(timeout.contains("authorization_timeout"), "{timeout}");
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none")
    );
    // The timeout prompt was denied/closed in the UI so a subsequent request is not blocked.
    set_decision(&mut session, &conn, "allow").await?;

    // Missing plugin.
    let missing_error = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": missing_conn, "capture": ["events", "errors"]}),
        )
        .await
        .unwrap_err();
    assert!(missing_error.contains("plugin_missing"), "{missing_error}");

    // Old plugin exposing only the legacy debug_ui surface.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": old_conn,
                "code": "package.loaded['nvim-mcp.ui'] = { available = function() return true end }; return true"
            }),
        )
        .await?;
    let old_error = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": old_conn, "capture": ["events", "errors"]}),
        )
        .await
        .unwrap_err();
    assert!(old_error.contains("plugin_incompatible"), "{old_error}");

    // Caller-supplied approval fields are ignored and cannot bypass denial.
    set_decision(&mut session, &conn, "deny").await?;
    let forged = session
        .call_raw(
            "debug_session",
            serde_json::json!({
                "action": "start",
                "connection_id": conn,
                "capture": ["events", "errors"],
                "approved": true,
                "decision": "allow"
            }),
        )
        .await
        .unwrap_err();
    assert!(forged.contains("authorization_denied"), "{forged}");
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none")
    );

    // A genuine approval after all failures creates exactly one healthy session.
    set_decision(&mut session, &conn, "allow").await?;
    let started = session
        .call(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events", "errors"]}),
        )
        .await?;
    assert_eq!(started["data"]["state"], serde_json::json!("recording"));
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn s04_two_clients_contend_and_cannot_read_each_other()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "shared", true)?;
    let mut owner = McpSession::start().await?;
    let mut other = McpSession::start().await?;
    let owner_conn = connect(&mut owner, &target).await?;
    let other_conn = connect(&mut other, &target).await?;
    set_decision(&mut owner, &owner_conn, "allow").await?;

    let started = owner
        .call(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": owner_conn, "capture": ["events", "errors"]}),
        )
        .await?;
    let session_id = started["data"]["session_id"].as_str().unwrap().to_string();
    let handle_id = started["data"]["handle_id"].as_str().unwrap().to_string();

    let busy = other
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": other_conn, "capture": ["events", "errors"]}),
        )
        .await
        .unwrap_err();
    assert!(
        busy.contains("busy") || busy.contains("capture_busy"),
        "{busy}"
    );

    for action in ["status", "stop", "clear"] {
        let error = other
            .call_raw(
                "debug_session",
                serde_json::json!({"action": action, "session_id": session_id}),
            )
            .await
            .unwrap_err();
        assert!(error.contains("unknown_session"), "{action}: {error}");
        let error = other
            .call_raw(
                "debug_session",
                serde_json::json!({"action": action, "handle_id": handle_id}),
            )
            .await
            .unwrap_err();
        assert!(
            error.contains("session_id") || error.contains("unknown_session"),
            "{action}: {error}"
        );
    }

    // The owner session is unaffected and still reports a single active owner.
    let status = owner
        .call(
            "debug_session",
            serde_json::json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    assert_eq!(status["data"]["state"], serde_json::json!("recording"));
    assert!(
        target_status(&mut owner, &owner_conn)
            .await?
            .contains("capture: active")
    );
    let stopped = owner
        .call(
            "debug_session",
            serde_json::json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    assert_eq!(
        stopped["data"]["cleanup"]["status"],
        serde_json::json!("confirmed"),
        "{stopped}"
    );
    owner.close().await;
    other.close().await;
    Ok(())
}

#[tokio::test]
async fn s05_activation_failure_rolls_back_and_keeps_existing_ui_grant()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "work", true)?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_decision(&mut session, &conn, "allow").await?;
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'UI-STABLE'}); return true"
            }),
        )
        .await?;

    // An existing live UI grant stays independent of capture sessions.
    let grant = session
        .call(
            "debug_ui",
            serde_json::json!({"action": "request", "connection_id": conn, "permissions": ["observe"]}),
        )
        .await?;
    let handle = grant["data"]["handle_id"].as_str().unwrap().to_string();
    session
        .call(
            "debug_ui",
            serde_json::json!({"action": "attach", "handle_id": handle}),
        )
        .await?;
    let before = session
        .call(
            "debug_ui",
            serde_json::json!({"action": "observe", "handle_id": handle}),
        )
        .await?;
    assert!(
        before["data"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "UI-STABLE"),
        "{before}"
    );

    // Inject a failure after reservation and approval; activation must roll
    // back the reservation and leave the existing UI grant usable.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "vim.g.nvim_mcp_capture_fail_stage = 'activate'; return true"
            }),
        )
        .await?;
    let failed = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events", "errors"]}),
        )
        .await
        .unwrap_err();
    assert!(failed.contains("collector_install_failed"), "{failed}");
    let status = target_status(&mut session, &conn).await?;
    assert!(status.contains("capture: none"), "{status}");

    let after = session
        .call(
            "debug_ui",
            serde_json::json!({"action": "observe", "handle_id": handle}),
        )
        .await?;
    assert!(
        after["data"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "UI-STABLE"),
        "old UI handle must remain usable after capture rollback: {after}"
    );

    // Without the injected failure a fresh capture session starts normally.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "vim.g.nvim_mcp_capture_fail_stage = nil; return true"
            }),
        )
        .await?;
    let started = session
        .call(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events", "errors"]}),
        )
        .await?;
    assert_eq!(started["data"]["state"], serde_json::json!("recording"));
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: active")
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn local_commands_stop_and_revoke_the_active_capture()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "local", true)?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_decision(&mut session, &conn, "allow").await?;

    let first = session
        .call(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events", "errors"]}),
        )
        .await?;
    let first_session = first["data"]["session_id"].as_str().unwrap().to_string();
    let first_handle = first["data"]["handle_id"].as_str().unwrap().to_string();

    let command_status = session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "vim.cmd('NvimMcpDebugStatus'); return vim.g.nvim_mcp_debug_status_text"
            }),
        )
        .await?;
    let text = command_status["result"].as_str().unwrap_or_default();
    assert!(text.contains("capture: active"), "{text}");
    assert!(text.contains(&first_handle), "{text}");

    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "vim.cmd('NvimMcpDebugStop'); return vim.g.nvim_mcp_debug_status_text"
            }),
        )
        .await?;
    let frozen = session
        .call(
            "debug_session",
            serde_json::json!({"action": "status", "session_id": first_session}),
        )
        .await?;
    assert_eq!(
        frozen["data"]["state"],
        serde_json::json!("frozen"),
        "{frozen}"
    );
    assert_eq!(
        frozen["data"]["cleanup"]["status"],
        serde_json::json!("confirmed"),
        "{frozen}"
    );
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none")
    );

    // A new capture can start; local revoke closes it and refuses reads.
    let second = session
        .call(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events", "errors"]}),
        )
        .await?;
    let second_session = second["data"]["session_id"].as_str().unwrap().to_string();
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "vim.cmd('NvimMcpDebugRevoke'); return vim.g.nvim_mcp_debug_status_text"
            }),
        )
        .await?;
    let revoked = session
        .call(
            "debug_session",
            serde_json::json!({"action": "status", "session_id": second_session}),
        )
        .await?;
    assert_eq!(
        revoked["data"]["state"],
        serde_json::json!("closed"),
        "{revoked}"
    );
    assert_eq!(revoked["data"]["cleared"], serde_json::json!(true));
    let warnings = revoked["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.as_str().unwrap_or_default().contains("revoked")),
        "{revoked}"
    );
    let stop_after_revoke = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "stop", "session_id": second_session}),
        )
        .await
        .unwrap_err();
    assert!(
        stop_after_revoke.contains("authorization_revoked"),
        "{stop_after_revoke}"
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn s06_collector_receipts_and_old_protocol_are_rejected_cleanly()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = start_target(dir.path(), "receipts", true)?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_decision(&mut session, &conn, "allow").await?;
    let baseline = session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "format": "json",
                "code": "return #vim.api.nvim_get_autocmds({ event = 'WinNew' })"
            }),
        )
        .await?;
    let baseline_autocmds = baseline["result"].clone();
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "vim.g.s06_orig_start = require('nvim-mcp.recorder').start; return true"
            }),
        )
        .await?;

    // Collector start throws.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "require('nvim-mcp.recorder').start = function() error('s06-boost') end; return true"
            }),
        )
        .await?;
    let thrown = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events"]}),
        )
        .await
        .unwrap_err();
    assert!(thrown.contains("collector_install_failed"), "{thrown}");
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none"),
        "throw left a reservation"
    );

    // Collector start returns no receipt at all.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "require('nvim-mcp.recorder').start = function() return nil end; return true"
            }),
        )
        .await?;
    let empty = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events"]}),
        )
        .await
        .unwrap_err();
    assert!(empty.contains("collector_invalid_receipt"), "{empty}");
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none"),
        "empty receipt left a reservation"
    );

    // Partial installation followed by a missing-field receipt must clean up
    // the collectors that were already installed.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "require('nvim-mcp.recorder').start = function(opts) local original = vim.g.s06_orig_start; local result = original(opts); return { started = true, handle_id = opts.handle_id, scopes = {} } end; return true"
            }),
        )
        .await?;
    let partial = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events"]}),
        )
        .await
        .unwrap_err();
    assert!(partial.contains("collector_invalid_receipt"), "{partial}");
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none"),
        "partial receipt left a reservation"
    );
    let after_partial = session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "format": "json",
                "code": "return { autocmds = #vim.api.nvim_get_autocmds({ event = 'WinNew' }), recorder = require('nvim-mcp.recorder').snapshot('missing').state }"
            }),
        )
        .await?;
    let result = after_partial
        .get("result")
        .cloned()
        .unwrap_or(after_partial);
    assert_eq!(
        result["autocmds"], baseline_autocmds,
        "partial activation left event autocmds installed: {result}"
    );
    assert_eq!(result["recorder"], serde_json::json!("absent"), "{result}");

    // Restoring the real collector allows a clean retry.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "require('nvim-mcp.recorder').start = vim.g.s06_orig_start; return true"
            }),
        )
        .await?;
    let started = session
        .call(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events", "errors"]}),
        )
        .await?;
    assert_eq!(started["data"]["state"], serde_json::json!("recording"));
    let session_id = started["data"]["session_id"].as_str().unwrap().to_string();
    let stopped = session
        .call(
            "debug_session",
            serde_json::json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    assert_eq!(
        stopped["data"]["cleanup"]["status"],
        serde_json::json!("confirmed")
    );
    session
        .call(
            "debug_session",
            serde_json::json!({"action": "clear", "session_id": session_id}),
        )
        .await?;

    // An old protocol-2 plugin cannot guarantee filtered evidence and must be
    // rejected before reserving or installing anything.
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": conn,
                "code": "local ui = require('nvim-mcp.ui'); vim.g.s06_orig_caps = ui.capture_capabilities; ui.capture_capabilities = function() local c = vim.g.s06_orig_caps(); c.protocol = 2; c.filtered_errors = nil; c.frame_evidence = nil; c.source_binding = nil; return c end; return true"
            }),
        )
        .await?;
    let old = session
        .call_raw(
            "debug_session",
            serde_json::json!({"action": "start", "connection_id": conn, "capture": ["events"]}),
        )
        .await
        .unwrap_err();
    assert!(old.contains("plugin_incompatible"), "{old}");
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none"),
        "old protocol reserved a capture owner"
    );
    session.close().await;
    Ok(())
}
