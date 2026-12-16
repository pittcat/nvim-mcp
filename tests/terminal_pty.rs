//! Managed PTY integration checks (T058, T061, T062, T064, T065, T067).

mod common;

use std::time::Duration;

use common::McpSession;

#[tokio::test]
async fn t058_t061_t062_t064_t065_pty_lifecycle_input_resize_and_recover()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let created = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": "pty",
                "cols": 50,
                "rows": 12
            }),
        )
        .await?;
    assert_eq!(created["data"]["status"], serde_json::json!("ready"));
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let input = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "terminal_input",
                "experiment_id": id,
                "keys": "i中文ABC<Esc>"
            }),
        )
        .await?;
    assert_eq!(input["data"]["accepted"], serde_json::json!(true));
    let mut text = String::new();
    for _ in 0..30 {
        let observed = session
            .call(
                "debug_sandbox",
                serde_json::json!({"action": "observe_terminal", "experiment_id": id}),
            )
            .await?;
        text = observed["data"]["text"].as_str().unwrap_or("").to_string();
        if text.contains("中文ABC") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(text.contains("中文ABC"), "{text:?}");

    // Resize two ways and verify the observed VT dimensions follow.
    for (cols, rows) in [(120u16, 40u16), (80u16, 24u16)] {
        let resized = session
            .call(
                "debug_sandbox",
                serde_json::json!({
                    "action": "resize",
                    "experiment_id": id,
                    "cols": cols,
                    "rows": rows
                }),
            )
            .await?;
        assert_eq!(resized["data"]["resize"]["cols"], serde_json::json!(cols));
        let observed = session
            .call(
                "debug_sandbox",
                serde_json::json!({"action": "observe_terminal", "experiment_id": id}),
            )
            .await?;
        assert_eq!(observed["data"]["cols"], serde_json::json!(cols));
        assert_eq!(observed["data"]["rows"], serde_json::json!(rows));
    }
    let bad = session
        .call_raw(
            "debug_sandbox",
            serde_json::json!({"action": "resize", "experiment_id": id, "cols": 0, "rows": 24}),
        )
        .await
        .unwrap_err();
    assert!(
        bad.contains("dimensions") || bad.contains("positive"),
        "{bad}"
    );

    // Recover accepts only selected control keys and never replays input.
    let recovered = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "recover", "experiment_id": id, "control_key": "enter"}),
        )
        .await?;
    assert_eq!(
        recovered["data"]["recovered"]["input_replayed"],
        serde_json::json!(false)
    );
    assert_eq!(recovered["data"]["auto_retry"], serde_json::json!(false));
    let bad_recover = session
        .call_raw(
            "debug_sandbox",
            serde_json::json!({"action": "recover", "experiment_id": id, "control_key": "i中文ABC"}),
        )
        .await
        .unwrap_err();
    assert!(bad_recover.contains("control key"), "{bad_recover}");

    let destroyed = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "destroy", "experiment_id": id}),
        )
        .await?;
    assert_eq!(
        destroyed["data"]["cleanup"]["process_reaped"],
        serde_json::json!(true)
    );
    assert_eq!(
        destroyed["data"]["cleanup"]["directory_removed"],
        serde_json::json!(true)
    );
    session.close().await;
    Ok(())
}
