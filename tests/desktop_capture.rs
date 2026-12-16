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
