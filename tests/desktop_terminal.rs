//! Desktop terminal adapter checks that do not require a live display
//! (T078 missing Kitty cleanup and explicit unsupported/unavailable errors).

mod common;

use common::McpSession;

#[tokio::test]
async fn t078_missing_kitty_fails_with_cleanup_and_no_half_started_resources()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start_with_env(&[("PATH", "/nonexistent")]).await?;
    let error = session
        .call_raw(
            "debug_sandbox",
            serde_json::json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": "kitty",
                "cols": 80,
                "rows": 24
            }),
        )
        .await
        .unwrap_err();
    assert!(error.contains("kitty"), "{error}");
    let list = session
        .call("debug_sandbox", serde_json::json!({"action":"list"}))
        .await;
    if let Ok(list) = list {
        assert!(list["data"]["experiments"].as_array().unwrap().is_empty());
    }
    session.close().await;
    Ok(())
}
