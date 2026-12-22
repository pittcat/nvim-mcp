//! Phase 2 checks (B1-B8): regions, display columns, literal text_at,
//! per-line regex matching and bounded failure evidence.

mod common;

use common::McpSession;

async fn create(
    session: &mut McpSession,
    backend: &str,
    cols: u16,
    rows: u16,
) -> Result<String, Box<dyn std::error::Error>> {
    let created = session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": backend,
                "cols": cols,
                "rows": rows
            }),
        )
        .await?;
    Ok(created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string())
}

async fn run(
    session: &mut McpSession,
    id: &str,
    steps: serde_json::Value,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    session
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action": "run",
                "experiment_id": id,
                "steps": steps,
                "timeout_ms": 5000
            }),
        )
        .await
}

async fn destroy(session: &mut McpSession, id: &str) -> Result<(), Box<dyn std::error::Error>> {
    session
        .call(
            "debug_sandbox",
            serde_json::json!({"action": "destroy", "experiment_id": id}),
        )
        .await?;
    Ok(())
}

fn set_lines_command(lines: &[serde_json::Value]) -> serde_json::Value {
    let payload = serde_json::to_string(lines).unwrap_or_else(|_| "[]".to_string());
    serde_json::json!({
        "type": "command",
        "command": format!(
            "lua vim.api.nvim_buf_set_lines(0, 0, -1, false, vim.json.decode({}))",
            serde_json::to_string(&payload).unwrap()
        )
    })
}

#[tokio::test]
async fn a3_static_wait_deadline_is_not_early_and_success_returns_promptly()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    for backend in ["persistent", "pty"] {
        let id = create(&mut session, backend, 40, 10).await?;
        let started = std::time::Instant::now();
        let report = run(
            &mut session,
            &id,
            serde_json::json!([
                {"type": "command", "command": "lua vim.api.nvim_buf_set_lines(0, 0, -1, false, {'READY'})"},
                {"type": "screen_wait", "condition": "text_present", "text": "NEVER-APPEARS", "timeout_ms": 1000},
                {"type": "screen_wait", "condition": "text_present", "text": "READY", "timeout_ms": 1000}
            ]),
        )
        .await?;
        let elapsed = started.elapsed();
        assert_eq!(
            report["data"]["run"]["failed_index"],
            serde_json::json!(1),
            "{backend}: {report}"
        );
        let timeout = &report["data"]["run"]["steps"][1];
        assert_eq!(
            timeout["status"],
            serde_json::json!("timeout"),
            "{backend}: {timeout}"
        );
        let elapsed_ms = timeout["result"]["elapsed_ms"]
            .as_u64()
            .or_else(|| timeout["duration_ms"].as_u64())
            .unwrap_or(0);
        assert!(
            (950..=1500).contains(&elapsed_ms),
            "{backend} static wait timing: elapsed_ms={elapsed_ms}, report={report}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "{backend} static wait took {elapsed:?}"
        );
        // A satisfied wait under normal load returns well inside the deadline.
        let fast = run(
            &mut session,
            &id,
            serde_json::json!([
                {"type": "screen_wait", "condition": "text_present", "text": "READY", "timeout_ms": 1000}
            ]),
        )
        .await?;
        assert_eq!(
            fast["data"]["verdict"],
            serde_json::json!("pass"),
            "{backend}: {fast}"
        );
        let fast_ms = fast["data"]["run"]["steps"][0]["result"]["elapsed_ms"]
            .as_u64()
            .unwrap_or(0);
        assert!(
            fast_ms < 500,
            "{backend} prompt wait took {fast_ms} ms: {fast}"
        );
        destroy(&mut session, &id).await?;
    }
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b1_b2_regions_and_error_boundaries_persistent() -> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let id = create(&mut session, "persistent", 30, 8).await?;

    let report = run(
        &mut session,
        &id,
        serde_json::json!([
            set_lines_command(&[
                serde_json::json!("中文ABC  "),
                serde_json::json!("Loading"),
                serde_json::json!("  sentinel")
            ]),
            {"type": "screen"},
            {"type": "screen", "frame_id": "step:1", "region": {"row": 0, "col": 0, "width": 9, "height": 1}},
            {"type": "screen", "frame_id": "step:1", "region": {"row": 0, "col": 0, "width": 2, "height": 1}},
            {"type": "screen", "frame_id": "step:1", "region": {"row": 0, "col": 0, "width": 9, "height": 2}},
            {"type": "resize", "width": 40, "height": 10},
            {"type": "screen", "frame_id": "step:1", "region": {"row": 0, "col": 0, "width": 9, "height": 1}}
        ]),
    )
    .await?;
    assert_eq!(
        report["data"]["verdict"],
        serde_json::json!("pass"),
        "{report}"
    );
    let steps = report["data"]["run"]["steps"].as_array().unwrap();
    let full = &steps[1]["result"];
    let full_id = full["frame_id"].as_str().unwrap().to_string();
    let space_region = &steps[2]["result"];
    assert_eq!(space_region["frame_id"], serde_json::json!(full_id));
    assert_eq!(
        space_region["region"],
        serde_json::json!({"row": 0, "col": 0, "width": 9, "height": 1})
    );
    assert_eq!(space_region["width"], serde_json::json!(9));
    assert_eq!(space_region["row_count"], serde_json::json!(1));
    assert_eq!(space_region["lines"], serde_json::json!(["中文ABC  "]));
    assert_eq!(space_region["frame_size"], full["size"]);
    let wide = &steps[3]["result"];
    assert_eq!(wide["lines"], serde_json::json!(["中"]));
    let two_rows = &steps[4]["result"];
    assert_eq!(two_rows["height"], serde_json::json!(2));
    assert_eq!(two_rows["lines"][0], serde_json::json!("中文ABC  "));
    assert_eq!(two_rows["lines"][1], serde_json::json!("Loading  "));
    assert!(!two_rows.to_string().contains("SENTINEL"));
    let old_region = &steps[6]["result"];
    assert_eq!(old_region["frame_id"], serde_json::json!(full_id));
    assert_eq!(old_region["lines"], serde_json::json!(["中文ABC  "]));
    assert_eq!(old_region["frame_size"]["width"], serde_json::json!(30));

    let invalid_cases = [
        (
            serde_json::json!({"row": 0, "col": 0, "width": 0, "height": 1}),
            "invalid_region",
        ),
        (
            serde_json::json!({"row": 0, "col": 0, "width": 1, "height": 0}),
            "invalid_region",
        ),
        (
            serde_json::json!({"row": -1, "col": 0, "width": 1, "height": 1}),
            "region_out_of_bounds",
        ),
        (
            serde_json::json!({"row": 0, "col": -1, "width": 1, "height": 1}),
            "region_out_of_bounds",
        ),
        (
            serde_json::json!({"row": 0, "col": 0, "width": 1000, "height": 1}),
            "region_out_of_bounds",
        ),
        (
            serde_json::json!({"row": 9, "col": 0, "width": 1, "height": 2}),
            "region_out_of_bounds",
        ),
        (
            serde_json::json!({"row": 0, "col": 1, "width": 1, "height": 1}),
            "region_boundary",
        ),
        (
            serde_json::json!({"row": 0, "col": 0, "width": 1, "height": 1}),
            "region_boundary",
        ),
    ];
    for (region, expected) in invalid_cases {
        let report = run(
            &mut session,
            &id,
            serde_json::json!([{"type": "screen", "region": region}]),
        )
        .await?;
        let step = &report["data"]["run"]["steps"][0];
        assert_eq!(step["status"], serde_json::json!("error"), "{step}");
        assert_eq!(
            step["result"]["error_type"],
            serde_json::json!(expected),
            "{step}"
        );
    }
    // Exactly matching the wide-character cell boundary succeeds.
    let exact = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen", "region": {"row": 0, "col": 0, "width": 2, "height": 1}},
            {"type": "screen", "region": {"row": 0, "col": 0, "width": 40, "height": 10}}
        ]),
    )
    .await?;
    assert_eq!(
        exact["data"]["verdict"],
        serde_json::json!("pass"),
        "{exact}"
    );

    destroy(&mut session, &id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b3_b4_display_columns_text_at_and_stacked_graphemes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let id = create(&mut session, "persistent", 40, 6).await?;
    let grapheme_line = "e\u{301}😀中  X";
    let report = run(
        &mut session,
        &id,
        serde_json::json!([
            set_lines_command(&[serde_json::json!(grapheme_line), serde_json::json!("中文ABC")]),
            {"type": "screen"},
            {"type": "screen_assert", "line": 1, "col": 0, "text_at": "中文ABC"},
            {"type": "screen_assert", "line": 1, "col": 4, "text_at": "ABC"},
            {"type": "screen_assert", "line": 1, "col": 0, "text_at": "中"},
            {"type": "screen_assert", "line": 1, "col": 0, "text": "中"},
            {"type": "screen_assert", "frame_id": "step:1", "line": 1, "col": 1, "text": "中"},
            {"type": "screen_assert", "line": 1, "col": 0, "op": "eq", "value": "中文ABC"}
        ]),
    )
    .await?;
    // The old single-cell assertion at col 1 fails (no silent wide expansion).
    assert_eq!(
        report["data"]["verdict"],
        serde_json::json!("fail"),
        "{report}"
    );
    let steps = report["data"]["run"]["steps"].as_array().unwrap();
    assert_eq!(steps[1]["status"], serde_json::json!("ok"), "{report}");
    assert_eq!(steps[2]["status"], serde_json::json!("ok"), "{report}");
    assert_eq!(steps[3]["status"], serde_json::json!("ok"), "{report}");
    assert_eq!(steps[4]["status"], serde_json::json!("ok"), "{report}");
    assert_eq!(steps[5]["status"], serde_json::json!("ok"), "{report}");
    assert_eq!(steps[6]["status"], serde_json::json!("failed"), "{report}");
    assert_eq!(
        steps[6]["result"]["frame_id"],
        steps[1]["result"]["frame_id"]
    );
    let frame = &steps[1]["result"];
    assert!(frame["lines"][0].as_str().unwrap().contains("e\u{301}😀中"));
    // `text_at` on the combined line: é occupies col 0 (1 cell), 😀 cols
    // 1..3, 中 cols 3..5, two spaces cols 5..7, X at preset col 7.
    let ok = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "line": 0, "col": 0, "text_at": "e\u{301}😀中  X"},
            {"type": "screen_assert", "line": 0, "col": 7, "text_at": "X"},
            {"type": "screen_assert", "line": 0, "col": 5, "text_at": "  X"},
            {"type": "screen_assert", "line": 0, "col": 1, "text_at": "😀"}
        ]),
    )
    .await?;
    assert_eq!(ok["data"]["verdict"], serde_json::json!("pass"), "{ok}");
    let boundary = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "line": 0, "col": 2, "text_at": "中"}
        ]),
    )
    .await?;
    assert_eq!(boundary["data"]["verdict"], serde_json::json!("invalid"));
    assert_eq!(
        boundary["data"]["run"]["steps"][0]["result"]["error_type"],
        serde_json::json!("wide_char_boundary")
    );
    let wrong_col = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "line": 0, "col": 8, "text_at": "X"}
        ]),
    )
    .await?;
    assert_eq!(wrong_col["data"]["verdict"], serde_json::json!("fail"));

    // Region cutting the wide character is rejected rather than silently
    // expanding.
    let region_boundary = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen", "region": {"row": 1, "col": 0, "width": 1, "height": 1}}
        ]),
    )
    .await?;
    assert_eq!(
        region_boundary["data"]["run"]["steps"][0]["result"]["error_type"],
        serde_json::json!("region_boundary")
    );

    // Same display-column behavior on a PTY backend.
    let pty = create(&mut session, "pty", 40, 12).await?;
    let pty_report = run(
        &mut session,
        &pty,
        serde_json::json!([
            {"type": "keys", "keys": "ie\u{301}😀中  X<Esc>"},
            {"type": "screen_wait", "condition": "text_present", "text": "X", "timeout_ms": 3000},
            {"type": "screen"},
            {"type": "screen_assert", "line": 0, "col": 7, "text_at": "X"}
        ]),
    )
    .await?;
    assert_eq!(
        pty_report["data"]["verdict"],
        serde_json::json!("pass"),
        "{pty_report}"
    );
    destroy(&mut session, &pty).await?;
    destroy(&mut session, &id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b4_grapheme_matrix_and_cursor_columns_persistent_and_pty()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let line = "e\u{301}😀👨‍👩‍👧‍👦\u{e0b0}\u{f000}中  X";
    for backend in ["persistent", "pty"] {
        let id = create(&mut session, backend, 60, 8).await?;
        let report = run(
            &mut session,
            &id,
            serde_json::json!([
                {"type": "keys", "keys": format!("i{line}<Esc>")},
                {"type": "lua", "code": "return 'sync'"},
                {"type": "screen_wait", "condition": "text_present", "text": "X", "timeout_ms": 3000},
                {"type": "screen_wait", "condition": "idle", "idle_ms": 80, "timeout_ms": 1500},
                {"type": "screen"},
                {"type": "screen_assert", "line": 0, "col": 0, "text_at": line},
                {"type": "screen_assert", "line": 0, "col": 11, "text_at": "X"},
                {"type": "screen_assert", "line": 0, "col": 9, "text_at": "  X"},
                {"type": "screen_assert", "cursor_row": 0, "cursor_col": 11}
            ]),
        )
        .await?;
        assert_eq!(
            report["data"]["verdict"],
            serde_json::json!("pass"),
            "{backend}: {report}"
        );
        let wrong = run(
            &mut session,
            &id,
            serde_json::json!([
                {"type": "screen_assert", "line": 0, "col": 10, "text_at": "X"}
            ]),
        )
        .await?;
        assert_eq!(
            wrong["data"]["verdict"],
            serde_json::json!("fail"),
            "{backend}: {wrong}"
        );
        let boundary = run(
            &mut session,
            &id,
            serde_json::json!([
                {"type": "screen_assert", "line": 0, "col": 2, "text_at": "👨‍👩‍👧‍👦"}
            ]),
        )
        .await?;
        assert_eq!(
            boundary["data"]["run"]["steps"][0]["result"]["error_type"],
            serde_json::json!("wide_char_boundary"),
            "{backend}: {boundary}"
        );
        destroy(&mut session, &id).await?;
    }
    session.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a desktop session with Kitty; run on the controlled desktop runners"]
async fn b4_grapheme_matrix_and_cursor_columns_kitty() -> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let line = "e\u{301}😀👨‍👩‍👧‍👦\u{e0b0}\u{f000}中  X";
    let id = create(&mut session, "kitty", 60, 8).await?;
    let report = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "keys", "keys": format!("i{line}<Esc>")},
            {"type": "lua", "code": "return 'sync'"},
            {"type": "screen_wait", "condition": "text_present", "text": "X", "timeout_ms": 3000},
            {"type": "screen_wait", "condition": "idle", "idle_ms": 80, "timeout_ms": 1500},
            {"type": "screen"},
            {"type": "screen_assert", "line": 0, "col": 0, "text_at": line},
            {"type": "screen_assert", "line": 0, "col": 11, "text_at": "X"},
            {"type": "screen_assert", "line": 0, "col": 9, "text_at": "  X"},
            {"type": "screen_assert", "cursor_row": 0, "cursor_col": 11}
        ]),
    )
    .await?;
    assert_eq!(
        report["data"]["verdict"],
        serde_json::json!("pass"),
        "kitty: {report}"
    );
    let wrong = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "line": 0, "col": 10, "text_at": "X"}
        ]),
    )
    .await?;
    assert_eq!(
        wrong["data"]["verdict"],
        serde_json::json!("fail"),
        "{wrong}"
    );
    destroy(&mut session, &id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b5_b6_b7_b8_matching_evidence_and_pattern_validation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let id = create(&mut session, "persistent", 30, 8).await?;

    // Region-scoped regex matching must not match outside the region or
    // across lines.
    let report = run(
        &mut session,
        &id,
        serde_json::json!([
            set_lines_command(&[
                serde_json::json!("Loading"),
                serde_json::json!("Found 12 results"),
                serde_json::json!("outside-shell sentinel")
            ]),
            {"type": "screen"},
            {"type": "screen_wait", "condition": "text_present", "pattern": "Load[a-z]+", "timeout_ms": 1000},
            {"type": "screen_assert", "pattern": "Found \\d+ results", "region": {"row": 1, "col": 0, "width": 30, "height": 1}}
        ]),
    )
    .await?;
    assert_eq!(
        report["data"]["verdict"],
        serde_json::json!("pass"),
        "{report}"
    );

    // Pattern only in the box outside the region, across lines, or after
    // disappearance must not match.
    let outside = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_wait", "condition": "text_present", "pattern": "Loading.*Found", "region": {"row": 0, "col": 0, "width": 30, "height": 1}, "timeout_ms": 120},
            {"type": "screen_assert", "pattern": "Found \\d+ results", "region": {"row": 2, "col": 0, "width": 30, "height": 1}}
        ]),
    )
    .await?;
    assert_eq!(
        outside["data"]["verdict"],
        serde_json::json!("invalid"),
        "{outside}"
    );
    assert_eq!(
        outside["data"]["run"]["steps"][0]["status"],
        serde_json::json!("timeout")
    );
    assert_eq!(
        outside["data"]["run"]["steps"][0]["result"]["matched"],
        serde_json::json!(false)
    );
    let cross_line = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "pattern": "Loading.Found", "region": {"row": 0, "col": 0, "width": 30, "height": 2}}
        ]),
    )
    .await?;
    assert_eq!(cross_line["data"]["verdict"], serde_json::json!("fail"));

    // Invalid, oversized, conflicting and over-budget patterns fail before
    // executing anything else.
    let conflict = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "text": "Loading", "pattern": "Load"},
            {"type": "lua", "code": "return 'must not run'"}
        ]),
    )
    .await?;
    assert_eq!(
        conflict["data"]["run"]["failed_index"],
        serde_json::json!(0)
    );
    assert_eq!(
        conflict["data"]["run"]["steps"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        conflict["data"]["run"]["steps"][0]["result"]["match_error"],
        serde_json::json!("conflicting_match_args")
    );
    let invalid = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_wait", "condition": "text_present", "pattern": "[", "timeout_ms": 200}
        ]),
    )
    .await?;
    assert_eq!(invalid["data"]["verdict"], serde_json::json!("invalid"));
    assert_eq!(
        invalid["data"]["run"]["steps"][0]["result"]["error_type"],
        serde_json::json!("invalid_pattern")
    );
    let huge_pattern = "a".repeat(4097);
    let huge = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "pattern": huge_pattern}
        ]),
    )
    .await?;
    assert_eq!(
        huge["data"]["run"]["steps"][0]["result"]["error_type"],
        serde_json::json!("pattern_too_large")
    );
    let budget = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "pattern": "(?:a{1000}){1000}"}
        ]),
    )
    .await?;
    assert_eq!(
        budget["data"]["run"]["steps"][0]["result"]["error_type"],
        serde_json::json!("pattern_budget_exceeded")
    );

    // Literal dot versus wildcard dot.
    run(
        &mut session,
        &id,
        serde_json::json!([set_lines_command(&[
            serde_json::json!("a.b"),
            serde_json::json!("axb")
        ])]),
    )
    .await?;
    let literal = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "pattern": "a\\.b", "region": {"row": 0, "col": 0, "width": 10, "height": 1}},
            {"type": "screen_assert", "pattern": "a.b", "region": {"row": 1, "col": 0, "width": 10, "height": 1}},
            {"type": "screen_assert", "text": "a.b", "region": {"row": 1, "col": 0, "width": 10, "height": 1}}
        ]),
    )
    .await?;
    assert_eq!(literal["data"]["verdict"], serde_json::json!("fail"));
    assert_eq!(
        literal["data"]["run"]["steps"][0]["status"],
        serde_json::json!("ok")
    );
    assert_eq!(
        literal["data"]["run"]["steps"][1]["status"],
        serde_json::json!("ok")
    );
    assert_eq!(
        literal["data"]["run"]["steps"][2]["status"],
        serde_json::json!("failed")
    );

    // B7: failure returns evidence from the asserted frame even after an
    // immediate redraw; bounded excerpt comes from the same frame.
    run(
        &mut session,
        &id,
        serde_json::json!([set_lines_command(&[
            serde_json::json!("Loading"),
            serde_json::json!("SENTINEL-OUTSIDE")
        ])]),
    )
    .await?;
    let failed = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen"},
            {"type": "command", "command": "lua vim.defer_fn(function() vim.api.nvim_buf_set_lines(0, 0, 2, false, {'Dashboard', 'UPDATED'}) end, 120)"},
            {"type": "screen_assert", "frame_id": "step:0", "text": "Dashboard", "region": {"row": 0, "col": 0, "width": 20, "height": 1}},
            {"type": "lua", "code": "return 'must not run'"}
        ]),
    )
    .await?;
    assert_eq!(failed["data"]["run"]["failed_index"], serde_json::json!(2));
    let failure = &failed["data"]["run"]["steps"][2]["result"];
    let original_frame_id = failed["data"]["run"]["steps"][0]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(failure["frame_id"], serde_json::json!(original_frame_id));
    assert_eq!(failure["step"], serde_json::json!(2));
    assert_eq!(failure["backend"], serde_json::json!("persistent"));
    assert_eq!(
        failure["position"],
        serde_json::json!({"row": 0, "col": 0, "width": 20, "height": 1})
    );
    assert_eq!(failure["expected"], serde_json::json!("Dashboard"));
    let actual_text = failure["actual"].as_str().unwrap_or("");
    assert!(actual_text.contains("Loading"), "actual={actual_text:?}");
    assert!(failure["elapsed_ms"].is_u64());
    assert_eq!(failure["has_evidence"], serde_json::json!(true));
    let excerpt = &failure["excerpt"];
    assert_eq!(excerpt["frame_id"], serde_json::json!(original_frame_id));
    let excerpt_line = excerpt["lines"][0].as_str().unwrap_or("");
    assert_eq!(excerpt_line.trim_end(), "Loading");
    assert_eq!(excerpt_line.chars().count(), 20);
    assert!(!excerpt.to_string().contains("SENTINEL-OUTSIDE"));
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    let after = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_assert", "text": "Dashboard"},
            {"type": "screen", "frame_id": serde_json::json!(original_frame_id)}
        ]),
    )
    .await?;
    assert_eq!(
        after["data"]["verdict"],
        serde_json::json!("pass"),
        "{after}"
    );
    assert_eq!(
        after["data"]["run"]["steps"][1]["result"]["lines"][0],
        serde_json::json!("Loading")
    );

    // B8: timeout with no frame explicitly has no evidence; timeout with
    // frames includes a bounded, region-limited excerpt.
    let temporary = create(&mut session, "temporary", 30, 8).await?;
    let no_frame = run(
        &mut session,
        &temporary,
        serde_json::json!([
            {"type": "screen_wait", "condition": "text_present", "text": "never", "timeout_ms": 60}
        ]),
    )
    .await?;
    assert_eq!(no_frame["data"]["verdict"], serde_json::json!("invalid"));
    assert_eq!(
        no_frame["data"]["run"]["steps"][0]["status"],
        serde_json::json!("timeout")
    );
    let timeout_evidence = &no_frame["data"]["run"]["steps"][0]["result"];
    assert_eq!(timeout_evidence["has_evidence"], serde_json::json!(false));
    assert!(timeout_evidence["excerpt"].is_null());
    assert!(timeout_evidence["actual"].is_null());
    assert!(timeout_evidence["last_frame"].is_null());
    destroy(&mut session, &temporary).await?;

    let timeout = run(
        &mut session,
        &id,
        serde_json::json!([
            {"type": "screen_wait", "condition": "text_present", "text": "Missing", "region": {"row": 0, "col": 0, "width": 10, "height": 1}, "timeout_ms": 80}
        ]),
    )
    .await?;
    assert_eq!(timeout["data"]["verdict"], serde_json::json!("invalid"));
    assert_eq!(
        timeout["data"]["run"]["steps"][0]["status"],
        serde_json::json!("timeout")
    );
    let evidence = &timeout["data"]["run"]["steps"][0]["result"];
    assert_eq!(evidence["has_evidence"], serde_json::json!(true));
    assert_eq!(
        evidence["position"],
        serde_json::json!({"row": 0, "col": 0, "width": 10, "height": 1})
    );
    assert_eq!(
        evidence["region"],
        serde_json::json!({"row": 0, "col": 0, "width": 10, "height": 1})
    );
    assert!(evidence["elapsed_ms"].as_u64().unwrap() >= 60);
    assert!(evidence["excerpt"]["lines"].as_array().unwrap().len() <= 5);
    assert!(!evidence["excerpt"].to_string().contains("SENTINEL"));

    // B8: a long pattern / long line excerpt stays within 5 lines and 4 KiB
    // and remains valid UTF-8.
    let long_frame = create(&mut session, "persistent", 500, 10).await?;
    let long_text = "e\u{301}".repeat(500);
    let long_report = run(
        &mut session,
        &long_frame,
        serde_json::json!([
            set_lines_command(&[
                serde_json::json!(long_text),
                serde_json::json!(long_text),
                serde_json::json!(long_text)
            ]),
            {"type": "screen_assert", "text": "NOT-PRESENT"}
        ]),
    )
    .await?;
    let failure = &long_report["data"]["run"]["steps"][1]["result"];
    let excerpt = &failure["excerpt"];
    let lines = excerpt["lines"].as_array().unwrap();
    assert!(lines.len() <= 5);
    let rendered = excerpt["text"].as_str().unwrap();
    assert!(rendered.len() <= 4096);
    assert!(std::str::from_utf8(rendered.as_bytes()).is_ok());
    assert_eq!(excerpt["truncated"], serde_json::json!(true));
    destroy(&mut session, &long_frame).await?;

    destroy(&mut session, &id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b8_region_wait_timeout_after_resize_never_leaks_outside_text()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let id = create(&mut session, "pty", 60, 12).await?;
    let line = format!("INSIDE{}OUTSIDE-SENTINEL", " ".repeat(20));
    let setup = run(
        &mut session,
        &id,
        serde_json::json!([
            set_lines_command(&[serde_json::json!(line)]),
            {"type": "screen_wait", "condition": "text_present", "text": "INSIDE", "timeout_ms": 3000},
            {"type": "screen"}
        ]),
    )
    .await?;
    assert_eq!(
        setup["data"]["verdict"],
        serde_json::json!("pass"),
        "{setup}"
    );

    let wait_id = session
        .send_call(
            "debug_sandbox",
            serde_json::json!({
                "action": "run",
                "experiment_id": id,
                "steps": [{
                    "type": "screen_wait",
                    "condition": "text_present",
                    "text": "NEVER-APPEARS",
                    "region": {"row": 0, "col": 0, "width": 20, "height": 1},
                    "timeout_ms": 500
                }]
            }),
        )
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let resize_id = session
        .send_call(
            "debug_sandbox",
            serde_json::json!({
                "action": "resize",
                "experiment_id": id,
                "cols": 10,
                "rows": 12
            }),
        )
        .await?;
    let responses = session.read_responses(&[wait_id, resize_id]).await?;
    let wait_envelope = &responses[&wait_id];
    let wait_text = wait_envelope["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    let wait_report: serde_json::Value = serde_json::from_str(wait_text)?;
    let step = &wait_report["data"]["run"]["steps"][0];
    assert_eq!(
        step["status"],
        serde_json::json!("timeout"),
        "{wait_report}"
    );
    assert!(
        !wait_text.contains("OUTSIDE-SENTINEL"),
        "region-scoped timeout leaked outside text: {wait_report}"
    );
    assert_eq!(
        step["result"]["excerpt"],
        serde_json::Value::Null,
        "invalid region must not fall back to whole-frame excerpt: {wait_report}"
    );
    assert_eq!(step["result"]["last_frame"]["lines"], serde_json::json!([]));
    assert!(
        responses[&resize_id].get("error").is_none(),
        "resize failed: {}",
        responses[&resize_id]
    );

    destroy(&mut session, &id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn theme_get_screen_reads_fixed_region_with_attributes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = McpSession::start().await?;
    let id = create(&mut session, "persistent", 20, 5).await?;
    let report = run(
        &mut session,
        &id,
        serde_json::json!([
            {
                "type": "lua",
                "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'COLOR-ROW'}); vim.api.nvim_set_hl(0, 'ThemeRegion', { fg = 0x123456, bg = 0x654321 }); local ns = vim.api.nvim_create_namespace('theme_ui_regions'); vim.api.nvim_buf_set_extmark(0, ns, 0, 0, { end_row = 0, end_col = 5, hl_group = 'ThemeRegion' }); return true"
            },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(
        report["data"]["run"]["completed"],
        serde_json::json!(true),
        "{report}"
    );
    let frame_id = report["data"]["run"]["steps"][1]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();
    let screen = session
        .call(
            "theme_get_screen",
            serde_json::json!({
                "experiment_id": id,
                "frame_id": frame_id,
                "region": {"row": 0, "col": 0, "width": 10, "height": 1}
            }),
        )
        .await?;
    assert_eq!(screen["data"]["frame_id"], serde_json::json!(frame_id));
    let runs = screen["data"]["lines"][0]["runs"].as_array().unwrap();
    let run = runs
        .iter()
        .find(|run| run["text"] == serde_json::json!("COLOR"))
        .expect("COLOR run");
    let attr = &screen["data"]["attributes"][&run["hl_id"].to_string()];
    assert_eq!(attr["foreground"], serde_json::json!("#123456"));
    assert_eq!(attr["background"], serde_json::json!("#654321"));
    destroy(&mut session, &id).await?;
    session.close().await;
    Ok(())
}
