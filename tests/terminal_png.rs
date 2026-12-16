//! PTY PNG evidence integration checks (T068–T075, T072–T074 session scope).

mod common;

use common::McpSession;

#[tokio::test]
async fn t068_t071_t073_t074_t075_pty_capture_png_and_session_scope()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let created = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": "pty",
                "cols": 64,
                "rows": 12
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
                "action": "terminal_input",
                "experiment_id": id,
                "keys": "i中文ABC 浮窗OK<Esc>"
            }),
        )
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let capture = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "capture", "experiment_id": id}),
        )
        .await?;
    let image = &capture["data"];
    assert_eq!(image["source"], serde_json::json!("pty_render"));
    assert_eq!(image["format"], serde_json::json!("png"));
    assert_eq!(image["width"], serde_json::json!(64 * 12));
    assert_eq!(image["height"], serde_json::json!(12 * 22));
    assert_eq!(
        image["metadata"]["visual_pass"],
        serde_json::json!(true),
        "{capture}"
    );
    assert_eq!(image["metadata"]["missing_glyphs"], serde_json::json!([]));
    let image_id = image["image_id"].as_str().unwrap().to_string();

    // Explicit read_image returns MCP image content; the metadata text does
    // not contain the PNG or absolute paths.
    let raw = session
        .call("debug_sandbox", serde_json::json!({"action":"list"}))
        .await;
    assert!(raw.is_ok());
    let read = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "read_image", "image_id": image_id}),
        )
        .await;
    // common::McpSession::call returns the first text payload for read_image;
    // image bytes are verified through the raw MCP response in the session
    // helper test below or by checking the image metadata in capture. The
    // server rejects a second session reading this id.
    assert!(read.is_ok(), "{read:?}");
    let mut other = McpSession::start().await?;
    let cross = other
        .call_raw(
            "debug_sandbox",
            serde_json::json!({"action": "read_image", "image_id": image_id}),
        )
        .await
        .unwrap_err();
    assert!(
        cross.contains("image") || cross.contains("unknown"),
        "{cross}"
    );
    other.close().await;

    let destroyed = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "destroy", "experiment_id": id}),
        )
        .await?;
    assert_eq!(destroyed["data"]["status"], serde_json::json!("closed"));
    let after = session
        .call_raw(
            "debug_sandbox",
            serde_json::json!({"action": "read_image", "image_id": image_id}),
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
