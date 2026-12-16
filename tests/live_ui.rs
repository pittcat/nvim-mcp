//! Live UI authorization integration checks (T035, T036, T037, T043).
//! Self-contained against the built stdio binary and a real Neovim process.

mod common;

use std::{process::Stdio, time::Duration};

use common::{McpSession, find_binary};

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
        .prefix("nvim-mcp-live-ui-")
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
    let child = std::process::Command::new(find_binary("nvim"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = std::time::Instant::now();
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

#[tokio::test]
async fn t036_missing_plugin_is_refused_before_any_attachment()
-> Result<(), Box<dyn std::error::Error>> {
    let work = start_work_nvim(false)?;
    let mut session = McpSession::start().await?;
    let connected = session
        .call("connect", serde_json::json!({"target": work.socket}))
        .await?;
    let connection_id = connected["connection_id"].as_str().unwrap().to_string();
    let error = session
        .call_raw(
            "debug_ui",
            serde_json::json!({
                "action": "request",
                "connection_id": connection_id,
                "permissions": ["observe"]
            }),
        )
        .await
        .unwrap_err();
    assert!(
        error.contains("plugin_missing") || error.contains("nvim-mcp.ui"),
        "{error}"
    );
    let list = session
        .call("debug_ui", serde_json::json!({"action": "list"}))
        .await?;
    assert!(list["data"]["grants"].as_array().unwrap().is_empty());
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn t035_t037_t043_grant_is_target_scoped_and_detach_preserves_target()
-> Result<(), Box<dyn std::error::Error>> {
    let work_a = start_work_nvim(true)?;
    let work_b = start_work_nvim(true)?;
    let mut session = McpSession::start().await?;
    let a_conn = session
        .call("connect", serde_json::json!({"target": work_a.socket}))
        .await?["connection_id"]
        .as_str()
        .unwrap()
        .to_string();
    let b_conn = session
        .call("connect", serde_json::json!({"target": work_b.socket}))
        .await?["connection_id"]
        .as_str()
        .unwrap()
        .to_string();
    // Ambiguous request without a target is refused (T035).
    let ambiguous = session
        .call_raw(
            "debug_ui",
            serde_json::json!({"action": "request", "permissions": ["observe"]}),
        )
        .await
        .unwrap_err();
    assert!(
        ambiguous.contains("target_ambiguous") || ambiguous.contains("ambiguous"),
        "{ambiguous}"
    );

    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": a_conn,
                "code": "vim.g.nvim_mcp_ui_auto_decision = 'allow'; vim.api.nvim_buf_set_lines(0, 0, -1, false, {'TARGET-A'}); return true"
            }),
        )
        .await?;
    session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": b_conn,
                "code": "vim.g.nvim_mcp_ui_auto_decision = 'allow'; vim.api.nvim_buf_set_lines(0, 0, -1, false, {'TARGET-B'}); return true"
            }),
        )
        .await?;

    let grant = session
        .call(
            "debug_ui",
            serde_json::json!({
                "action": "request",
                "connection_id": a_conn,
                "permissions": ["observe"]
            }),
        )
        .await?;
    let handle = grant["data"]["handle_id"].as_str().unwrap().to_string();
    session
        .call(
            "debug_ui",
            serde_json::json!({"action": "attach", "handle_id": handle}),
        )
        .await?;
    let observed = session
        .call(
            "debug_ui",
            serde_json::json!({"action": "observe", "handle_id": handle}),
        )
        .await?;
    assert!(
        observed["data"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "TARGET-A")
    );
    // Using handle A while naming connection B is refused.
    let mismatch = session
        .call_raw(
            "debug_ui",
            serde_json::json!({
                "action": "observe",
                "handle_id": handle,
                "connection_id": b_conn
            }),
        )
        .await
        .unwrap_err();
    assert!(mismatch.contains("target_mismatch"), "{mismatch}");
    // Observe-only input is refused.
    let denied = session
        .call_raw(
            "debug_ui",
            serde_json::json!({"action": "input", "handle_id": handle, "keys": "X"}),
        )
        .await
        .unwrap_err();
    assert!(denied.contains("permission_denied"), "{denied}");
    // Detach preserves target A and leaves target B untouched.
    session
        .call(
            "debug_ui",
            serde_json::json!({"action": "detach", "handle_id": handle}),
        )
        .await?;
    let b_content = session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": b_conn,
                "format": "json",
                "code": "return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]"
            }),
        )
        .await?;
    assert_eq!(b_content["result"], serde_json::json!("TARGET-B"));
    let a_content = session
        .call(
            "exec_lua",
            serde_json::json!({
                "connection_id": a_conn,
                "format": "json",
                "code": "return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]"
            }),
        )
        .await?;
    assert_eq!(a_content["result"], serde_json::json!("TARGET-A"));
    session.close().await;
    Ok(())
}
