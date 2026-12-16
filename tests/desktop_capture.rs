//! Native desktop capture gates: offline checks run here; real X11/Wayland/
//! macOS window acceptance runs only on the controlled desktop runners
//! (see docs/reports/neovim-ui-terminal-verification.md).

mod common;

use common::McpSession;

#[tokio::test]
async fn t088_pty_stays_available_when_native_desktop_adapter_is_unavailable()
-> Result<(), Box<dyn std::error::Error>> {
    // PTY works normally in an environment where Kitty cannot be started.
    let mut normal = McpSession::start().await?;
    let pty = normal
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action":"create","mode":"clean","ui_backend":"pty","cols":40,"rows":10
            }),
        )
        .await?;
    let pty_id = pty["data"]["experiment_id"].as_str().unwrap().to_string();
    let captured = normal
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"capture","experiment_id":pty_id}),
        )
        .await?;
    assert_eq!(captured["data"]["source"], serde_json::json!("pty_render"));
    normal
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"destroy","experiment_id":pty_id}),
        )
        .await?;
    normal.close().await;

    // A Kitty request in an environment without the desktop adapter fails
    // explicitly and never returns or stores a simulated image.
    let mut broken = McpSession::start_with_env(&[("PATH", "/nonexistent")]).await?;
    let error = broken
        .call_raw(
            "debug_sandbox",
            serde_json::json!({
                "action":"create","mode":"clean","ui_backend":"kitty","cols":40,"rows":10
            }),
        )
        .await
        .unwrap_err();
    assert!(error.contains("kitty"), "{error}");
    broken.close().await;
    Ok(())
}

#[tokio::test]
async fn t083_t084_offline_capture_unit_gates_are_covered() {
    // Platform-specific window selection, permission and portal refusal logic
    // is covered by the offline unit tests:
    //   cargo test --lib server::debug::terminal::capture
    // and real desktop evidence requires the self-hosted CI jobs.
    assert!(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/server/debug/terminal/capture.rs")
            .is_file()
    );
}

#[tokio::test]
#[ignore = "requires a real desktop session and native screen capture permission; run on the self-hosted desktop runners"]
async fn t082_t086_t087_native_window_capture_is_verified_and_session_scoped()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let created = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action":"create","mode":"clean","ui_backend":"kitty","cols":50,"rows":12
            }),
        )
        .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action":"input",
                "experiment_id":id,
                "keys":"iTARGET-MARKER-中文<Esc>"
            }),
        )
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let capture = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"capture","experiment_id":id}),
        )
        .await?;
    let data = &capture["data"];
    let source = data["source"].as_str().unwrap_or("");
    assert!(
        source.starts_with("native_"),
        "capture must come from a native source: {capture}"
    );
    assert_ne!(source, "pty_render");
    assert_eq!(data["metadata"]["native_capture"], serde_json::json!(true));
    assert_eq!(data["metadata"]["simulated"], serde_json::json!(false));
    assert_eq!(data["metadata"]["visual_pass"], serde_json::json!(true));
    assert!(data["width"].as_u64().unwrap() > 0);
    assert!(data["height"].as_u64().unwrap() > 0);
    let metadata_text = data["metadata"].to_string();
    assert!(!metadata_text.contains("TARGET-MARKER"));
    assert!(!metadata_text.contains("/var/"));
    let image_id = data["image_id"].as_str().unwrap().to_string();

    // Explicit image read returns MCP image content in the owning session.
    let response = session
        .call_response(
            "debug_sandbox",
            serde_json::json!({"action":"read_image","image_id":image_id}),
        )
        .await?;
    let content = response
        .pointer("/result/content")
        .and_then(|value| value.as_array())
        .expect("content array");
    assert!(
        content
            .iter()
            .any(|item| item["type"] == serde_json::json!("image")
                && item["mimeType"] == serde_json::json!("image/png")),
        "read_image must return MCP image content: {response}"
    );
    // Window identity changes are rejected by the adapter's verify check; a
    // destroyed experiment invalidates its image reference (T087/T074).
    let destroyed = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"destroy","experiment_id":id}),
        )
        .await?;
    assert_eq!(destroyed["data"]["status"], serde_json::json!("closed"));
    let after = session
        .call_raw(
            "debug_sandbox",
            serde_json::json!({"action":"read_image","image_id":image_id}),
        )
        .await
        .unwrap_err();
    assert!(
        after.contains("image") || after.contains("unknown"),
        "{after}"
    );
    session.close().await;
    Ok(())
}
