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

#[tokio::test]
#[ignore = "requires a desktop session with Kitty; run on the self-hosted desktop runners"]
async fn t076_t077_t079_t080_t081_kitty_control_ownership_input_resize_and_close()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let a = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action":"create","mode":"clean","ui_backend":"kitty","cols":50,"rows":12
            }),
        )
        .await?;
    let b = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action":"create","mode":"clean","ui_backend":"kitty","cols":50,"rows":12
            }),
        )
        .await?;
    let a_id = a["data"]["experiment_id"].as_str().unwrap().to_string();
    let b_id = b["data"]["experiment_id"].as_str().unwrap().to_string();
    let a_pid = a["data"]["pid"].as_u64().unwrap() as u32;

    // Two dedicated instances share the same generated title prefix, but
    // input reaches only the selected instance (T076).
    session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"input","experiment_id":a_id,"keys":"iKITTY-A<Esc>"}),
        )
        .await?;
    session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"input","experiment_id":b_id,"keys":"iKITTY-B<Esc>"}),
        )
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let obs_a = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"observe_terminal","experiment_id":a_id}),
        )
        .await?;
    let obs_b = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"observe_terminal","experiment_id":b_id}),
        )
        .await?;
    let text_a = obs_a["data"]["text"].as_str().unwrap_or("");
    let text_b = obs_b["data"]["text"].as_str().unwrap_or("");
    assert!(
        text_a.contains("KITTY-A") && !text_a.contains("KITTY-B"),
        "{text_a}"
    );
    assert!(
        text_b.contains("KITTY-B") && !text_b.contains("KITTY-A"),
        "{text_b}"
    );

    // Resize reports actual window columns/rows (T079).
    let resized = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"resize","experiment_id":a_id,"cols":60,"rows":20}),
        )
        .await?;
    assert_eq!(resized["data"]["actual"]["cols"], serde_json::json!(60));
    assert_eq!(resized["data"]["actual"]["rows"], serde_json::json!(20));

    // Recovery sends one selected control key once (T080).
    let recovered = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"recover","experiment_id":a_id,"control_key":"ctrl-c"}),
        )
        .await?;
    assert_eq!(
        recovered["data"]["recovered"]["recovered"],
        serde_json::json!(true)
    );
    assert_eq!(recovered["data"]["auto_retry"], serde_json::json!(false));

    let destroyed = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"destroy","experiment_id":a_id}),
        )
        .await?;
    assert_eq!(
        destroyed["data"]["cleanup"]["process_reaped"],
        serde_json::json!(true)
    );
    assert!(
        !process_alive(a_pid),
        "Kitty process {a_pid} must be reaped"
    );
    // The other dedicated instance remains usable after A is closed (T081).
    let still_b = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"observe_terminal","experiment_id":b_id}),
        )
        .await?;
    assert!(
        still_b["data"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("KITTY-B")
    );
    session
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"destroy","experiment_id":b_id}),
        )
        .await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a desktop session with Kitty; run on the self-hosted desktop runners"]
async fn a1_a4_a6b_kitty_screen_wait_assert_and_step_references()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let created = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": "kitty",
                "cols": 60,
                "rows": 16
            }),
        )
        .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let report = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "run",
                "experiment_id": id,
                "timeout_ms": 5000,
                "steps": [
                    {"type": "screen"},
                    {"type": "keys", "keys": "iKITTY中文ABC<Esc>"},
                    {"type": "screen_wait", "condition": "changed", "since": "step:0", "timeout_ms": 3000},
                    {"type": "screen_wait", "condition": "text_present", "pattern": "KITTY中文", "timeout_ms": 3000},
                    {"type": "screen_assert", "frame_id": "step:3", "text": "KITTY中文ABC"},
                    {"type": "screen", "frame_id": "step:0"},
                    {"type": "screen_diff", "base": "step:0", "target": "step:2"}
                ]
            }),
        )
        .await?;
    assert_eq!(
        report["data"]["verdict"],
        serde_json::json!("pass"),
        "{report}"
    );
    let steps = report["data"]["run"]["steps"].as_array().unwrap();
    let initial_id = steps[0]["result"]["frame_id"].as_str().unwrap();
    assert_eq!(
        steps[5]["result"]["frame_id"],
        serde_json::json!(initial_id)
    );
    assert_eq!(
        steps[6]["result"]["base_frame_id"],
        serde_json::json!(initial_id)
    );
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
    session.close().await;
    Ok(())
}

fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}
