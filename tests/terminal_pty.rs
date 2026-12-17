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

async fn create_pty(session: &mut McpSession) -> Result<(String, u32), Box<dyn std::error::Error>> {
    let created = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": "pty",
                "cols": 40,
                "rows": 12
            }),
        )
        .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid = created["data"]["pid"].as_u64().unwrap() as u32;
    Ok((id, pid))
}

async fn run_steps(
    session: &mut McpSession,
    id: &str,
    steps: serde_json::Value,
    timeout_ms: u64,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "run",
                "experiment_id": id,
                "steps": steps,
                "timeout_ms": timeout_ms
            }),
        )
        .await
}

#[tokio::test]
async fn a1_a3_a4_pty_wait_assert_evidence_and_source_loss()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let (id, _pid) = create_pty(&mut session).await?;

    let report = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "command", "command": "lua vim.defer_fn(function() vim.api.nvim_buf_set_lines(0, 0, 1, false, {'DELAYED中文ABC'}) end, 120)"},
            {"type": "screen_wait", "condition": "text_present", "text": "DELAYED中文ABC", "timeout_ms": 3000},
            {"type": "screen_assert", "frame_id": "step:1", "text": "DELAYED中文ABC"},
            {"type": "screen", "frame_id": "step:1"},
            {"type": "command", "command": "lua vim.api.nvim_buf_set_lines(0, 0, 1, false, {'CHANGED-LATER'})"},
            {"type": "screen_wait", "condition": "changed", "since": "step:3", "timeout_ms": 3000},
            {"type": "screen_diff", "base": "step:3", "target": "step:5"}
        ]),
        4000,
    )
    .await?;
    assert_eq!(
        report["data"]["verdict"],
        serde_json::json!("pass"),
        "{report}"
    );
    let steps = report["data"]["run"]["steps"].as_array().unwrap();
    let matched = &steps[1]["result"];
    assert_eq!(matched["matched"], serde_json::json!(true));
    assert!(matched["elapsed_ms"].as_u64().unwrap() >= 80);
    let matched_frame_id = matched["frame_id"].as_str().unwrap().to_string();
    assert_eq!(
        steps[2]["result"]["frame_id"],
        serde_json::json!(matched_frame_id)
    );
    let initial_frame_id = steps[3]["result"]["frame_id"].as_str().unwrap().to_string();
    let diff = &steps[6]["result"];
    assert_eq!(diff["base_frame_id"], serde_json::json!(initial_frame_id));
    assert_eq!(diff["changed"], serde_json::json!(true));

    let screen = run_steps(
        &mut session,
        &id,
        serde_json::json!([{"type": "screen"}]),
        4000,
    )
    .await?;
    let frame = &screen["data"]["run"]["steps"][0]["result"];
    let lines = frame["lines"].as_array().unwrap();
    let row = lines
        .iter()
        .position(|line| line.as_str().unwrap_or("").contains("CHANGED-LATER"))
        .expect("screen contains text");
    let line_text = lines[row].as_str().unwrap();
    let cursor = frame["cursor"].clone();
    assert!(
        cursor.is_object(),
        "PTY frame must expose a cursor: {frame}"
    );
    let assert_report = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "text": "CHANGED-LATER"},
            {"type": "screen_assert", "line": row, "text": line_text},
            {"type": "screen_assert", "line": row, "col": 0, "text": "C"},
            {"type": "screen_assert", "cursor_row": cursor["row"], "cursor_col": cursor["col"]}
        ]),
        4000,
    )
    .await?;
    assert_eq!(
        assert_report["data"]["verdict"],
        serde_json::json!("pass"),
        "{assert_report}"
    );
    let wrong_cell = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "line": row, "col": 1, "text": "C"}
        ]),
        4000,
    )
    .await?;
    assert_eq!(wrong_cell["data"]["verdict"], serde_json::json!("fail"));
    assert_eq!(
        wrong_cell["data"]["run"]["steps"][0]["status"],
        serde_json::json!("failed")
    );

    for (args, capability) in [
        (
            serde_json::json!({"type": "screen_assert", "float_path": "floats", "count": 1}),
            "float_geometry",
        ),
        (
            serde_json::json!({"type": "screen_assert", "mode": "normal"}),
            "mode",
        ),
        (
            serde_json::json!({"type": "screen", "width": 80}),
            "screen_size",
        ),
    ] {
        let report = run_steps(&mut session, &id, serde_json::json!([args]), 4000).await?;
        assert_eq!(report["data"]["verdict"], serde_json::json!("invalid"));
        let result = &report["data"]["run"]["steps"][0]["result"];
        assert_eq!(
            result["error_type"],
            serde_json::json!("unsupported_capability")
        );
        assert_eq!(
            result["capability"],
            serde_json::json!(capability),
            "{result}"
        );
    }

    session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "destroy", "experiment_id": id}),
        )
        .await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn a6b_a7_batch_step_references_and_stop_before_remaining_steps()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let (id, _pid) = create_pty(&mut session).await?;

    let report = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen"},
            {"type": "keys", "keys": "iHELLO<Esc>"},
            {"type": "screen_wait", "condition": "changed", "since": "step:0", "timeout_ms": 3000},
            {"type": "screen", "frame_id": "step:0"},
            {"type": "screen_diff", "base": "step:0", "target": "step:2"}
        ]),
        4000,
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
        steps[3]["result"]["frame_id"],
        serde_json::json!(initial_id)
    );
    assert_eq!(
        steps[4]["result"]["base_frame_id"],
        serde_json::json!(initial_id)
    );
    assert!(
        steps[4]["result"]["changed_lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["after"].as_str().unwrap_or("").contains("HELLO"))
    );

    let future = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen", "frame_id": "step:1"},
            {"type": "screen"}
        ]),
        4000,
    )
    .await?;
    assert_eq!(
        future["data"]["run"]["steps"][0]["result"]["error_type"],
        serde_json::json!("future_frame")
    );
    let non_frame = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen"},
            {"type": "keys", "keys": "iX<Esc>"},
            {"type": "screen_assert", "frame_id": "step:1", "text": "X"}
        ]),
        4000,
    )
    .await?;
    assert_eq!(
        non_frame["data"]["run"]["steps"][2]["result"]["error_type"],
        serde_json::json!("invalid_frame_reference")
    );
    let cross_batch = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "frame_id": "step:0", "text": "HELLO"}
        ]),
        4000,
    )
    .await?;
    assert_eq!(
        cross_batch["data"]["run"]["steps"][0]["result"]["error_type"],
        serde_json::json!("future_frame")
    );

    let stopped = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "keys", "keys": "iBATCH<Esc>"},
            {"type": "screen_wait", "condition": "text_present", "text": "BATCH", "timeout_ms": 3000},
            {"type": "screen_assert", "text": "DEFINITELY-NOT-THERE"},
            {"type": "keys", "keys": "iMUST-NOT-BE-SENT<Esc>"}
        ]),
        4000,
    )
    .await?;
    assert_eq!(stopped["data"]["verdict"], serde_json::json!("fail"));
    assert_eq!(stopped["data"]["run"]["failed_index"], serde_json::json!(2));
    assert_eq!(stopped["data"]["run"]["steps"].as_array().unwrap().len(), 3);
    let observed = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "observe_terminal", "experiment_id": id}),
        )
        .await?;
    assert!(
        !observed["data"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("MUST-NOT-BE-SENT")
    );

    session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "destroy", "experiment_id": id}),
        )
        .await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn a3_closing_terminal_while_waiting_for_absence_reports_source_loss()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let (id, pid) = create_pty(&mut session).await?;
    let ready = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "keys", "keys": "iWAITME<Esc>"},
            {"type": "screen_wait", "condition": "text_present", "text": "WAITME", "timeout_ms": 3000}
        ]),
        4000,
    )
    .await?;
    assert_eq!(ready["data"]["verdict"], serde_json::json!("pass"));

    let killer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(180)).await;
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    });
    let report = run_steps(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_wait", "condition": "text_absent", "text": "WAITME", "timeout_ms": 2000}
        ]),
        3000,
    )
    .await?;
    killer.await.ok();
    assert_eq!(report["data"]["verdict"], serde_json::json!("invalid"));
    let step = &report["data"]["run"]["steps"][0];
    assert_eq!(step["result"]["matched"], serde_json::json!(false));
    assert_eq!(
        step["result"]["error_type"],
        serde_json::json!("source_lost")
    );
    assert_eq!(step["result"]["source_lost"], serde_json::json!(true));

    let _ = session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "destroy", "experiment_id": id}),
        )
        .await;
    session.close().await;
    Ok(())
}
