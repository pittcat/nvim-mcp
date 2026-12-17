//! Protocol compatibility checks for the UI/terminal additions (T089, T099,
//! T096). Runs the built stdio binary; no Neovim process is required for
//! schema and validation checks.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

async fn exchange(requests: &[(u64, serde_json::Value)]) -> Vec<serde_json::Value> {
    let mut child = tokio::process::Command::new(BIN)
        .args(["--connect", "manual"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn nvim-mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    let mut responses = Vec::new();
    let init = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "ui-protocol-test", "version": "1"}
        }
    });
    stdin
        .write_all(format!("{init}\n").as_bytes())
        .await
        .unwrap();
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .expect("initialize response timeout")
        .expect("read line")
        .expect("line");
    for (id, params) in requests {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": params,
        });
        stdin
            .write_all(format!("{}\n", request).as_bytes())
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let line = tokio::time::timeout(remaining, lines.next_line())
                .await
                .expect("tool response timeout")
                .expect("read response")
                .expect("response line");
            let value: serde_json::Value = serde_json::from_str(&line).expect("json line");
            if value.get("id") == Some(&serde_json::json!(id)) {
                responses.push(value);
                break;
            }
        }
    }
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.kill()).await;
    let _ = child.wait().await;
    responses
}

fn payload(response: &serde_json::Value) -> serde_json::Value {
    if let Some(text) = response
        .pointer("/result/content/0/text")
        .and_then(|value| value.as_str())
    {
        return serde_json::from_str(text).unwrap_or(serde_json::json!({ "text": text }));
    }
    response.clone()
}

#[tokio::test]
async fn t089_schema_exposes_new_fields_and_actions_over_stdio()
-> Result<(), Box<dyn std::error::Error>> {
    let mut child = tokio::process::Command::new(BIN)
        .args(["--connect", "manual"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let init = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"schema","version":"1"}}
    });
    stdin
        .write_all(format!("{init}\n{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}}\n").as_bytes())
        .await?;
    stdin.flush().await?;
    let mut listed = None;
    let mut second_listed = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while listed.is_none() || second_listed.is_none() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let line = tokio::time::timeout(remaining, lines.next_line())
            .await??
            .expect("line");
        let value: serde_json::Value = serde_json::from_str(&line)?;
        match value.get("id").and_then(|id| id.as_u64()) {
            Some(2) => listed = Some(value),
            Some(3) => second_listed = Some(value),
            _ => {}
        }
    }
    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
    let listed = listed.unwrap();
    let second = second_listed.unwrap();
    // Stdio list is stable between calls and includes both old and new tools.
    assert_eq!(
        listed["result"]["tools"].as_array().unwrap().len(),
        second["result"]["tools"].as_array().unwrap().len()
    );
    let tools = listed["result"]["tools"].as_array().unwrap();
    let find = |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap();
    let sandbox = find("debug_sandbox");
    assert!(
        sandbox.get("outputSchema").is_some(),
        "debug_sandbox must declare outputSchema"
    );
    for name in ["debug_reproduce_issue", "debug_ui"] {
        if let Some(tool) = tools.iter().find(|tool| tool["name"] == name) {
            assert!(
                tool.get("outputSchema").is_some(),
                "{name} must declare outputSchema"
            );
        }
    }
    let sandbox_props = &sandbox["inputSchema"]["properties"];
    for field in [
        "ui_backend",
        "rows",
        "cols",
        "terminal",
        "image_id",
        "control_key",
    ] {
        assert!(
            sandbox_props.get(field).is_some(),
            "debug_sandbox schema lacks {field}"
        );
    }
    let action_text = sandbox["inputSchema"]["$defs"]["SandboxAction"].to_string();
    for action in [
        "observe_terminal",
        "capture",
        "read_image",
        "recover",
        "resize",
        "input",
    ] {
        assert!(
            action_text.contains(&format!("\"{action}\"")),
            "missing action {action}; {action_text}"
        );
    }
    let health = find("debug_check_health");
    let health_props = &health["inputSchema"]["properties"];
    for field in ["component", "summary", "components"] {
        assert!(
            health_props.get(field).is_some(),
            "health schema lacks {field}"
        );
    }
    // debug_ui has an optional connection_id, so an unconnected stdio server
    // filters it out of tools/list (same as the other connection-aware debug
    // tools); when present its schema must expose the authorization fields.
    if let Some(ui) = tools.iter().find(|tool| tool["name"] == "debug_ui") {
        let ui_props = &ui["inputSchema"]["properties"];
        for field in ["action", "permissions", "ttl_ms", "handle_id"] {
            assert!(
                ui_props.get(field).is_some(),
                "debug_ui schema lacks {field}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn t089_capability_declarations_match_backend_semantics()
-> Result<(), Box<dyn std::error::Error>> {
    let responses = exchange(&[
        (
            2,
            serde_json::json!({
                "name": "debug_sandbox",
                "arguments": {"action": "plan", "mode": "clean", "ui_backend": "persistent"}
            }),
        ),
        (
            3,
            serde_json::json!({
                "name": "debug_sandbox",
                "arguments": {"action": "plan", "mode": "clean", "ui_backend": "pty"}
            }),
        ),
        (
            4,
            serde_json::json!({
                "name": "debug_sandbox",
                "arguments": {"action": "plan", "mode": "clean", "ui_backend": "kitty"}
            }),
        ),
    ])
    .await;
    let expected = [
        ("flush", false, true),
        ("parsed_output", true, false),
        ("observable_change", true, false),
    ];
    for (index, (basis, terminal, float_geometry)) in expected.into_iter().enumerate() {
        let caps = &payload(&responses[index])["data"]["plan"]["capabilities"];
        assert_eq!(caps["refresh_basis"], serde_json::json!(basis), "{caps}");
        for field in [
            "screen_wait",
            "screen_diff",
            "screen_assert",
            "screen_regions",
            "screen_pattern",
            "screen_text_at",
            "coordinate_text_literal_only",
        ] {
            assert_eq!(
                caps["supports"][field],
                serde_json::json!(true),
                "backend {index} {field}: {caps}"
            );
        }
        assert_eq!(
            caps["supports"]["screen_assert_float_geometry"],
            serde_json::json!(float_geometry),
            "{caps}"
        );
        assert_eq!(
            caps["supports"]["terminal_frames"],
            serde_json::json!(terminal),
            "{caps}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn t099_old_component_and_summary_validation_work_over_stdio() {
    let responses = exchange(&[
        (
            2,
            serde_json::json!({
                "name": "debug_check_health",
                "arguments": { "mode": "clean", "summary": true, "components": [] }
            }),
        ),
        (
            3,
            serde_json::json!({
                "name": "debug_check_health",
                "arguments": { "component": "vim.lsp", "summary": true, "components": ["vim.lsp"] }
            }),
        ),
        (
            4,
            serde_json::json!({
                "name": "debug_check_health",
                "arguments": { "mode": "clean" }
            }),
        ),
        (
            5,
            serde_json::json!({
                "name": "debug_sandbox",
                "arguments": { "action": "plan", "mode": "clean", "cols": 0 }
            }),
        ),
    ])
    .await;
    for (index, expected) in [
        (0usize, "non-empty components"),
        (1, "cannot be combined"),
        (2, "component is required"),
        (3, "cols must be between"),
    ] {
        let response = &responses[index];
        let text = response.to_string();
        assert!(
            text.contains(expected),
            "response {index} should mention {expected}: {text}"
        );
        assert!(
            response.get("error").is_some(),
            "expected protocol error: {text}"
        );
    }
}

#[tokio::test]
async fn t096_old_sandbox_create_plan_still_works_without_new_fields() {
    let responses = exchange(&[(
        2,
        serde_json::json!({
            "name": "debug_sandbox",
            "arguments": { "action": "plan", "mode": "clean" }
        }),
    )])
    .await;
    let payload = payload(&responses[0]);
    assert_eq!(payload["data"]["plan"]["mode"], serde_json::json!("clean"));
    assert_eq!(
        payload["data"]["plan"]["ui_backend"],
        serde_json::json!("temporary")
    );
    assert_eq!(payload["data"]["plan"]["rows"], serde_json::json!(24));
    assert_eq!(payload["data"]["plan"]["cols"], serde_json::json!(80));
}
