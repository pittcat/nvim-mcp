//! MCP tests for isolated experiments: sandbox, replay, health, profile and
//! bisect. Every instance is a child process owned by the server.

#![allow(clippy::await_holding_lock)]

use std::time::Duration;

use rmcp::serde_json::{Value, json};
use tracing_test::traced_test;

use super::profile::{ProfileOptions, run_profile};
use super::replay::Step;
use super::sandbox::{Sandbox, SandboxMode, SandboxSpec};
use super::test_support::*;

async fn create(service: &Mcp, arguments: Value) -> Result<Value, ToolError> {
    let mut arguments = arguments;
    arguments["action"] = json!("create");
    call(service, "debug_sandbox", arguments).await
}

async fn run(service: &Mcp, experiment: &str, steps: Value) -> Result<Value, ToolError> {
    call(
        service,
        "debug_sandbox",
        json!({ "action": "run", "experiment_id": experiment, "steps": steps }),
    )
    .await
}

async fn destroy(service: &Mcp, experiment: &str) -> Result<Value, ToolError> {
    call(
        service,
        "debug_sandbox",
        json!({ "action": "destroy", "experiment_id": experiment }),
    )
    .await
}

/// Experiment tests run one at a time so that the temp directory and the
/// process table can be compared before and after a test.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    test_lock()
}

fn step_status(run: &Value, index: usize) -> String {
    run["steps"][index]["status"]
        .as_str()
        .unwrap_or("missing")
        .to_string()
}

// =============================================================================
// U8: sandbox
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_modes_are_isolated_and_recyclable() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    let sentinel_dir = token_dir("sentinel");
    let sentinel = sentinel_dir.path().join("sentinel.txt");
    std::fs::write(&sentinel, "unchanged")?;

    // Running caller-supplied configuration needs an explicit confirmation.
    let refused = create(
        &service,
        json!({ "mode": "user_config", "config_path": fixture("debug/config") }),
    )
    .await;
    assert!(refused.unwrap_err().contains("confirm_trusted"));

    let plan = call(
        &service,
        "debug_sandbox",
        json!({ "action": "plan", "mode": "user_config", "config_path": fixture("debug/config") }),
    )
    .await?;
    assert_eq!(plan["data"]["plan"]["executes_user_code"], json!(true));
    assert!(
        plan["data"]["plan"]["entry"]
            .as_str()
            .unwrap()
            .ends_with("init.lua")
    );
    assert!(!array(&plan["data"]["plan"]["risks"]).is_empty());

    let modes = [
        ("clean", json!({ "mode": "clean" })),
        ("minimal", json!({ "mode": "minimal" })),
        (
            "user_config",
            json!({
                "mode": "user_config",
                "config_path": fixture("debug/config"),
                "confirm_trusted": true,
                "files": [sentinel]
            }),
        ),
        (
            "custom",
            json!({
                "mode": "custom",
                "config_path": fixture("debug/replay/init.lua"),
                "plugin_dirs": [fixture("debug/plugins/bisect/plugin-a")],
                "confirm_trusted": true
            }),
        ),
    ];

    let mut experiments = Vec::new();
    for (name, arguments) in modes {
        let created = create(&service, arguments).await?;
        let id = created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(created["data"]["status"], json!("ready"));
        assert_eq!(created["data"]["plan"]["mode"], json!(name));
        assert!(created["data"]["pid"].as_u64().unwrap() > 0);

        let environment = run(
            &service,
            &id,
            json!([{ "type": "query", "probe": "environment" }]),
        )
        .await?;
        assert_eq!(step_status(&environment["data"]["run"], 0), "ok");
        let data = &environment["data"]["run"]["steps"][0]["result"];
        let root = data["config"]["root"].as_str().unwrap();
        let cwd = data["cwd"].as_str().unwrap();
        assert!(root.contains("nvim-mcp-dbg-"), "private XDG config: {root}");
        assert!(
            cwd.contains("nvim-mcp-dbg-"),
            "private working directory: {cwd}"
        );

        match name {
            "clean" => {
                assert_eq!(data["config"]["entry_known"], json!(false));
            }
            "minimal" => {
                let leader = run(
                    &service,
                    &id,
                    json!([{ "type": "lua", "code": "return vim.g.mapleader" }]),
                )
                .await?;
                assert_eq!(
                    leader["data"]["run"]["steps"][0]["status"],
                    json!("ok"),
                    "{leader}"
                );
                assert_eq!(
                    leader["data"]["run"]["steps"][0]["result"]["returned"],
                    json!(" "),
                    "{leader}"
                );
            }
            "user_config" => {
                assert!(
                    data["config"]["entry"]
                        .as_str()
                        .unwrap()
                        .ends_with("xdg/config/nvim/init.lua")
                );
                let marker = run(
                    &service,
                    &id,
                    json!([{ "type": "lua", "code": "return vim.g.debug_config_fixture" }]),
                )
                .await?;
                assert_eq!(
                    marker["data"]["run"]["steps"][0]["result"]["returned"],
                    json!(true)
                );
                // The input was copied into the private working directory.
                let copied = run(
                    &service,
                    &id,
                    json!([{ "type": "lua", "code": "return vim.fn.filereadable(vim.fn.getcwd() .. '/sentinel.txt')" }]),
                )
                .await?;
                assert_eq!(
                    copied["data"]["run"]["steps"][0]["result"]["returned"],
                    json!(1)
                );
            }
            "custom" => {
                let runtime = run(
                    &service,
                    &id,
                    json!([{ "type": "query", "probe": "runtime" }]),
                )
                .await?;
                let first = runtime["data"]["run"]["steps"][0]["result"]["runtimepath"][0]
                    .as_str()
                    .unwrap()
                    .to_string();
                assert!(first.ends_with("plugins/plugin-a"), "{first}");
                let marker = run(
                    &service,
                    &id,
                    json!([{ "type": "lua", "code": "return vim.g.replay_fixture" }]),
                )
                .await?;
                assert_eq!(
                    marker["data"]["run"]["steps"][0]["result"]["returned"],
                    json!(true)
                );
            }
            _ => unreachable!(),
        }
        experiments.push((name, id));
    }

    // Experiment instances never show up in normal connection discovery.
    match call(&service, "get_targets", json!({})).await {
        Ok(targets) => {
            for target in array(&targets) {
                assert!(!target.as_str().unwrap().contains("nvim-mcp-dbg-"));
            }
        }
        Err(e) => assert!(e.contains("No Neovim targets found")),
    }

    let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    assert_eq!(array(&listed["data"]["experiments"]).len(), 4);

    for (name, id) in &experiments {
        let closed = destroy(&service, id).await?;
        assert_eq!(closed["data"]["status"], json!("closed"), "{name}");
        assert_eq!(closed["data"]["cleanup"]["process_reaped"], json!(true));
        assert_eq!(closed["data"]["cleanup"]["directory_removed"], json!(true));
        // Destroying twice reports that there is nothing left.
        assert!(
            destroy(&service, id)
                .await
                .unwrap_err()
                .contains("unknown experiment")
        );
    }

    let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    assert!(array(&listed["data"]["experiments"]).is_empty());

    // The working directory of the caller was never touched.
    assert_eq!(std::fs::read_to_string(&sentinel)?, "unchanged");

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_start_failure_and_hang_leave_nothing_behind() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let dirs_before = private_dirs();

    // A configuration that exits during start-up.
    let quit = token_dir("quit");
    std::fs::write(quit.path().join("init.lua"), "vim.cmd('cquit 1')")?;
    let failed = create(
        &service,
        json!({ "mode": "user_config", "config_path": quit.path(), "confirm_trusted": true }),
    )
    .await
    .unwrap_err();
    assert!(failed.contains("exited"), "{}", failed.message);
    let data = failed.data.expect("structured error");
    assert_eq!(data["error_type"], json!("sandbox_start_failed"));
    assert_eq!(data["stage"], json!("handshake"));
    assert_eq!(data["cleanup"]["process_reaped"], json!(true));
    assert_eq!(data["cleanup"]["directory_removed"], json!(true));
    assert_eq!(processes_with("nvim-mcp-dbg-test-quit-"), 0);

    // A configuration that hangs during start-up.
    let hang = token_dir("hang");
    std::fs::write(hang.path().join("init.lua"), BUSY_INIT)?;
    let timed_out = create(
        &service,
        json!({ "mode": "user_config", "config_path": hang.path(), "confirm_trusted": true }),
    )
    .await
    .unwrap_err();
    assert!(
        timed_out.contains("did not listen") || timed_out.contains("handshake"),
        "{}",
        timed_out.message
    );
    let data = timed_out.data.expect("structured error");
    assert_eq!(data["stage"], json!("handshake"));
    assert_eq!(data["cleanup"]["process_reaped"], json!(true));
    assert_eq!(data["cleanup"]["directory_removed"], json!(true));
    assert_eq!(processes_with("nvim-mcp-dbg-test-hang-"), 0);

    // No directory was left behind; an earlier test may still be cleaning up.
    assert!(private_dirs() <= dirs_before, "private directories leaked");
    let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    assert!(array(&listed["data"]["experiments"]).is_empty());

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_cancellation_reaps_the_child() -> TestResult {
    let _serial = serial();
    let dirs_before = private_dirs();
    let hang = token_dir("cancel");
    std::fs::write(hang.path().join("init.lua"), BUSY_INIT)?;
    let spec = SandboxSpec {
        mode: Some(SandboxMode::UserConfig),
        config_path: Some(hang.path().to_path_buf()),
        ..Default::default()
    };

    let cancelled = tokio::time::timeout(
        Duration::from_millis(500),
        Sandbox::create("cancel", &spec, &Default::default()),
    )
    .await;
    assert!(cancelled.is_err(), "the launch must still be pending");
    assert_eq!(processes_with("nvim-mcp-dbg-test-cancel-"), 0);
    // No directory was left behind; an earlier test may still be cleaning up.
    assert!(private_dirs() <= dirs_before, "private directories leaked");
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_rejects_escaping_symlink() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    let outside = token_dir("outside");
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "secret")?;
    let config = token_dir("symlink");
    std::fs::write(config.path().join("init.lua"), "vim.g.ok = true")?;
    std::os::unix::fs::symlink(&secret, config.path().join("linked.txt"))?;

    let refused = create(
        &service,
        json!({ "mode": "user_config", "config_path": config.path(), "confirm_trusted": true }),
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("escapes the trusted root"),
        "{}",
        refused.message
    );
    let data = refused.data.expect("structured error");
    assert_eq!(data["stage"], json!("prepare"));
    assert_eq!(data["cleanup"]["directory_removed"], json!(true));
    assert_eq!(std::fs::read_to_string(&secret)?, "secret");
    assert_eq!(processes_with("nvim-mcp-dbg-test-symlink-"), 0);

    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U9: replay
// =============================================================================

const REPLAY_STEPS: &str = r#"[
    { "type": "open", "path": "note.txt" },
    { "type": "trigger", "event": "BufWritePre" },
    {
        "type": "assert",
        "lua": "(vim.g.write_count_a or 0) + (vim.g.write_count_b or 0)",
        "op": "eq",
        "value": 1,
        "message": "one save must run one callback"
    },
    { "type": "lua", "code": "vim.g.reached_end = true" }
]"#;

const FIXED_CONFIG: &str = r#"
vim.g.replay_fixture = true
local group = vim.api.nvim_create_augroup("ReplayFixture", { clear = true })
vim.api.nvim_create_autocmd("BufWritePre", {
    group = group,
    pattern = "*",
    callback = function()
        vim.g.write_count_a = (vim.g.write_count_a or 0) + 1
    end,
})
"#;

#[tokio::test]
#[traced_test]
async fn test_debug_reproduce_issue_before_and_after_fix() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    let input = token_dir("input");
    let note = input.path().join("note.txt");
    std::fs::write(&note, "hello")?;

    let fixed = token_dir("fixed");
    std::fs::write(fixed.path().join("init.lua"), FIXED_CONFIG)?;

    let broken = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": fixture("debug/replay"),
            "confirm_trusted": true,
            "files": [note]
        }),
    )
    .await?;
    let broken_id = broken["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let repaired = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": fixed.path(),
            "confirm_trusted": true,
            "files": [note]
        }),
    )
    .await?;
    let repaired_id = repaired["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let steps: Value = serde_json::from_str(REPLAY_STEPS)?;
    let before = call(
        &service,
        "debug_reproduce_issue",
        json!({
            "experiment_id": broken_id,
            "steps": steps,
            "snapshot_sections": ["autocmds"]
        }),
    )
    .await?;
    assert_eq!(before["data"]["verdict"], json!("fail"));
    assert_eq!(before["data"]["run"]["failed_index"], json!(2));
    assert_eq!(
        array(&before["data"]["run"]["steps"]).len(),
        3,
        "later steps are not executed"
    );
    assert_eq!(step_status(&before["data"]["run"], 2), "failed");
    assert!(
        before["data"]["run"]["steps"][2]["message"]
            .as_str()
            .unwrap()
            .contains("one save must run one callback")
    );
    assert_eq!(
        before["data"]["run"]["steps"][2]["result"]["actual"],
        json!(2)
    );
    assert_eq!(
        before["data"]["snapshot_diff"]["sections"][0]["section"],
        json!("autocmds")
    );
    assert!(!array(&before["warnings"]).is_empty());

    // The step after the failed assertion never ran.
    let reached = run(
        &service,
        &broken_id,
        json!([{ "type": "lua", "code": "return vim.g.reached_end" }]),
    )
    .await?;
    assert_eq!(
        reached["data"]["run"]["steps"][0]["result"]["returned"],
        Value::Null
    );

    let after = call(
        &service,
        "debug_reproduce_issue",
        json!({
            "experiment_id": repaired_id,
            "steps": steps,
            "snapshot_sections": ["autocmds"]
        }),
    )
    .await?;
    assert_eq!(after["data"]["verdict"], json!("pass"), "{after}");
    assert_eq!(array(&after["data"]["run"]["steps"]).len(), 4, "{after}");

    // The same input on fresh instances shows where they differ. The steps
    // are not idempotent, so the earlier instances are not replayed.
    let fresh_broken = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": fixture("debug/replay"),
            "confirm_trusted": true,
            "files": [note]
        }),
    )
    .await?;
    let fresh_broken_id = fresh_broken["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let fresh_repaired = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": fixed.path(),
            "confirm_trusted": true,
            "files": [note]
        }),
    )
    .await?;
    let fresh_repaired_id = fresh_repaired["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let compared = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "compare",
            "experiment_id": fresh_broken_id,
            "other_experiment_id": fresh_repaired_id,
            "steps": steps
        }),
    )
    .await?;
    assert_eq!(compared["data"]["agree"], json!(false));
    assert_eq!(
        compared["data"]["differences"][2]["status_a"],
        json!("failed")
    );
    assert_eq!(compared["data"]["differences"][2]["status_b"], json!("ok"));
    assert_eq!(compared["data"]["differences"][2]["differs"], json!(true));

    // The original input file was never written to.
    assert_eq!(std::fs::read_to_string(&note)?, "hello");

    for id in [
        &broken_id,
        &repaired_id,
        &fresh_broken_id,
        &fresh_repaired_id,
    ] {
        destroy(&service, id).await?;
    }
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_reproduce_wait_timeout_stops_later_steps() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(&service, json!({ "mode": "clean" })).await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let answer = run(
        &service,
        &id,
        json!([
            { "type": "wait", "condition": "vim.g.never_set", "timeout_ms": 300 },
            { "type": "lua", "code": "vim.g.after_wait = true" }
        ]),
    )
    .await?;
    assert_eq!(answer["data"]["verdict"], json!("invalid"));
    assert_eq!(array(&answer["data"]["run"]["steps"]).len(), 1);
    assert_eq!(step_status(&answer["data"]["run"], 0), "timeout");
    assert_eq!(
        answer["data"]["run"]["steps"][0]["result"]["satisfied"],
        json!(false)
    );
    assert_eq!(
        answer["data"]["run"]["steps"][0]["result"]["last"],
        Value::Null
    );

    let after = run(
        &service,
        &id,
        json!([{ "type": "lua", "code": "return vim.g.after_wait" }]),
    )
    .await?;
    assert_eq!(
        after["data"]["run"]["steps"][0]["result"]["returned"],
        Value::Null
    );

    // A condition that becomes true is satisfied.
    let satisfied = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.g.ready = true" },
            { "type": "wait", "condition": "vim.g.ready", "timeout_ms": 1000 }
        ]),
    )
    .await?;
    assert_eq!(satisfied["data"]["verdict"], json!("pass"));
    assert_eq!(
        satisfied["data"]["run"]["steps"][1]["result"]["satisfied"],
        json!(true)
    );

    // An unknown probe is a failed step, not a failed tool call.
    let unknown = run(&service, &id, json!([{ "type": "query", "probe": "nope" }])).await?;
    assert_eq!(step_status(&unknown["data"]["run"], 0), "error");
    assert!(
        unknown["data"]["run"]["steps"][0]["message"]
            .as_str()
            .unwrap()
            .contains("unknown probe")
    );

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_check_health_separates_missing_component_from_report_errors() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": fixture("debug/replay"),
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let checked = call(
        &service,
        "debug_check_health",
        json!({ "experiment_id": id, "component": "vim.lsp" }),
    )
    .await?;
    assert_eq!(checked["data"]["status"], json!("checked"));
    assert!(!array(&checked["data"]["report"]).is_empty());
    assert!(checked["data"]["errors"].as_u64().is_some());
    assert_eq!(checked["data"]["cleanup"]["process_reaped"], json!(true));

    let missing = call(
        &service,
        "debug_check_health",
        json!({ "experiment_id": id, "component": "definitely_missing_component" }),
    )
    .await?;
    assert_eq!(missing["data"]["status"], json!("component_missing"));
    assert!(array(&missing["data"]["report"]).is_empty());

    // Running a caller-supplied configuration without an experiment is refused.
    let unconfirmed = call(
        &service,
        "debug_check_health",
        json!({ "mode": "user_config", "config_path": fixture("debug/replay"), "component": "vim.lsp" }),
    )
    .await;
    assert!(unconfirmed.unwrap_err().contains("confirm_trusted"));

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U12: profile
// =============================================================================

const PROFILE_STEPS: &str = r#"[
    {
        "type": "lua",
        "code": "vim.api.nvim_create_augroup('ProfileFixture', { clear = true })"
    },
    {
        "type": "lua",
        "code": "vim.api.nvim_create_autocmd('BufWritePre', { group = 'ProfileFixture', pattern = '*', callback = function() vim.g.slow_a = (vim.g.slow_a or 0) + 1 end })"
    },
    {
        "type": "lua",
        "code": "vim.api.nvim_create_autocmd('BufWritePre', { group = 'ProfileFixture', pattern = '*', callback = function() vim.g.slow_b = (vim.g.slow_b or 0) + 1 end })"
    },
    {
        "type": "lua",
        "code": "vim.api.nvim_create_autocmd('BufWritePre', { group = 'ProfileFixture', pattern = '*', callback = function() error('boom') end })"
    },
    { "type": "trigger", "event": "BufWritePre" }
]"#;

#[tokio::test]
#[traced_test]
async fn test_debug_profile_measures_startup_callbacks_and_lua() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(&service, json!({ "mode": "minimal" })).await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let steps: Value = serde_json::from_str(PROFILE_STEPS)?;
    let report = call(
        &service,
        "debug_profile",
        json!({
            "experiment_id": id,
            "measures": ["startup", "callbacks", "lua"],
            "samples": 2,
            "steps": steps
        }),
    )
    .await?;
    let data = &report["data"];
    assert_eq!(data["instances"], json!(2));

    // Start-up: one cold and one warm sample, each with its unit and condition.
    assert_eq!(array(&data["startup"]["cold"]["samples_ms"]).len(), 1);
    assert_eq!(array(&data["startup"]["warm"]["samples_ms"]).len(), 1);
    assert!(data["startup"]["cold"]["median_ms"].as_f64().unwrap() > 0.0);
    assert_eq!(data["startup"]["cold"]["unit"], json!("ms"));
    assert!(
        data["startup"]["warm"]["condition"]
            .as_str()
            .unwrap()
            .contains("XDG")
    );

    let runs = array(&data["runs"]);
    assert_eq!(runs[0]["condition"], json!("cold"));
    assert_eq!(runs[1]["condition"], json!("warm"));
    assert_eq!(runs[0]["startup"]["parsed"], json!(true));
    assert_eq!(runs[0]["instrumentation"]["wrapped"], json!(true));
    assert_eq!(runs[0]["instrumentation"]["conflict"], json!(false));
    assert_eq!(runs[0]["cleanup"]["process_reaped"], json!(true));

    // Each slow callback is recorded once per run; the error is rethrown.
    // Runtime plugins register callbacks of their own, so only the fixture
    // group is counted.
    let callbacks: Vec<&Value> = array(&runs[0]["callbacks"])
        .iter()
        .filter(|callback| callback["group"] == json!("ProfileFixture"))
        .collect();
    assert_eq!(
        callbacks.len(),
        3,
        "steps: {} callbacks: {}",
        runs[0]["steps"],
        runs[0]["callbacks"]
    );
    for callback in callbacks {
        assert_eq!(callback["count"], json!(1), "{callback}");
        assert_eq!(callback["event"], json!("BufWritePre"));
    }
    // Neovim reports a failing autocmd callback as a message, so the trigger
    // step itself succeeds; the rethrown error shows up in the messages.
    assert_eq!(step_status(&runs[0]["steps"], 4), "ok");
    let messages: Vec<&str> = array(&runs[0]["steps"]["messages"])
        .iter()
        .filter_map(|message| message.as_str())
        .collect();
    assert!(messages.join("\n").contains("boom"), "{messages:?}");

    let aggregated = find(array(&data["callbacks"]), |entry| {
        entry["event"] == json!("BufWritePre")
    });
    assert!(aggregated["count"].as_u64().unwrap() >= 6, "{aggregated}");
    assert_eq!(
        aggregated["runs"],
        json!(2),
        "{aggregated} all: {}",
        data["callbacks"]
    );
    assert_eq!(aggregated["errors"], json!(2), "{}", runs[0]["callbacks"]);
    assert_eq!(aggregated["unit"], json!("ms"));

    // Lua heap before and after, and the sampler state.
    assert!(runs[0]["lua"]["heap_kb"]["before"].as_f64().is_some());
    assert!(runs[0]["lua"]["heap_kb"]["after"].as_f64().is_some());
    assert!(runs[0]["lua"]["sampler"]["available"].is_boolean());
    assert!(!array(&data["not_covered"]).is_empty());

    let unknown = call(
        &service,
        "debug_profile",
        json!({ "experiment_id": id, "measures": ["nope"] }),
    )
    .await;
    assert!(unknown.unwrap_err().contains("unknown measure"));

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_instrumentation_skips_when_another_hook_exists() -> TestResult {
    let _serial = serial();
    let dir = token_dir("hook");
    let script = dir.path().join("report.lua");
    std::fs::write(
        &script,
        r#"
            local chunk = assert(loadfile(os.getenv("PROFILE_LUA")))
            local report = chunk('{"op":"report"}')
            io.stdout:write(vim.json.encode(report.data))
        "#,
    )?;
    let lua_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server/lua/debug");

    // Another wrapper is installed before the instrumentation loads.
    let output = std::process::Command::new(crate::test_utils::nvim_path())
        .args([
            "--headless",
            "-n",
            "-i",
            "NONE",
            "--cmd",
            "lua _G.__nvim_mcp_debug_autocmd_wrapper = function() end",
            "--cmd",
            &format!("luafile {}", lua_dir.join("instrument.lua").display()),
            "-l",
        ])
        .arg(&script)
        .env("NVIM_MCP_DEBUG_PROFILE", "callbacks")
        .env("PROFILE_LUA", lua_dir.join("profile.lua"))
        .stdin(std::process::Stdio::null())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data: Value = serde_json::from_slice(&output.stdout)?;

    assert_eq!(data["wrapped"], json!(false));
    assert_eq!(data["conflict"], json!(true));
    assert!(
        data["skipped_reason"]
            .as_str()
            .unwrap()
            .contains("another wrapper")
    );
    assert!(array(&data["callbacks"]).is_empty());
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_profile_cancellation_reaps_processes() -> TestResult {
    let _serial = serial();
    let dirs_before = private_dirs();
    let config = token_dir("profile-cancel");
    std::fs::write(
        config.path().join("init.lua"),
        "vim.g.profile_cancel = true",
    )?;
    let spec = SandboxSpec {
        mode: Some(SandboxMode::UserConfig),
        config_path: Some(config.path().to_path_buf()),
        ..Default::default()
    };
    let options = ProfileOptions {
        measures: vec!["callbacks".to_string()],
        samples: 3,
        steps: vec![Step::Wait {
            condition: "vim.g.never".to_string(),
            timeout_ms: Some(30_000),
        }],
        timeout: Duration::from_secs(30),
    };

    let cancelled =
        tokio::time::timeout(Duration::from_secs(2), run_profile(&spec, &options)).await;
    assert!(cancelled.is_err(), "profiling must still be running");
    assert_eq!(processes_with("nvim-mcp-dbg-test-profile-cancel-"), 0);
    // No directory was left behind; an earlier test may still be cleaning up.
    assert!(private_dirs() <= dirs_before, "private directories leaked");
    Ok(())
}

// =============================================================================
// U13: bisect
// =============================================================================

fn plugin_list() -> Value {
    json!([
        { "name": "plugin_a", "dir": fixture("debug/plugins/bisect/plugin-a"), "module": "plugin_a" },
        { "name": "plugin_b", "dir": fixture("debug/plugins/bisect/plugin-b"), "module": "plugin_b" },
        { "name": "plugin_c", "dir": fixture("debug/plugins/bisect/plugin-c"), "module": "plugin_c" }
    ])
}

const BISECT_STEPS: &str = r#"[
    { "type": "assert", "lua": "vim.g.conflict", "op": "falsy", "message": "a and b conflict" }
]"#;

async fn bisect_until_done(service: &Mcp, id: &str) -> Result<Value, ToolError> {
    for _ in 0..900 {
        let status = call(
            service,
            "debug_bisect_plugins",
            json!({ "action": "status", "bisect_id": id }),
        )
        .await?;
        if status["data"]["bisect"]["status"] != json!("running") {
            return Ok(status["data"]["bisect"].clone());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(ToolError {
        message: "bisect did not finish".to_string(),
        data: None,
    })
}

#[tokio::test]
#[traced_test]
async fn test_debug_bisect_finds_pairwise_conflict() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({ "mode": "bisect", "plugins": plugin_list(), "confirm_trusted": true }),
    )
    .await?;
    let experiment = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let steps: Value = serde_json::from_str(BISECT_STEPS)?;

    let started = call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "start", "experiment_id": experiment, "steps": steps }),
    )
    .await?;
    let id = started["data"]["bisect_id"].as_str().unwrap().to_string();
    assert_eq!(started["data"]["budget"], json!(32));

    let job = bisect_until_done(&service, &id).await?;
    let result = &job["result"];
    assert_eq!(job["status"], json!("done"));
    assert_eq!(result["status"], json!("candidate"), "{result}");
    assert_eq!(result["candidates"], json!(["plugin_a", "plugin_b"]));
    assert_eq!(result["single_results"]["plugin_a"], json!("pass"));
    assert_eq!(result["single_results"]["plugin_b"], json!("pass"));
    let verification = array(&result["removal_verification"]);
    assert_eq!(verification.len(), 2);
    assert!(
        verification
            .iter()
            .all(|entry| entry["outcome"] == json!("pass"))
    );
    assert!(result["trials_run"].as_u64().unwrap() <= 32);
    assert!(array(&result["trials"]).len() >= 9);

    destroy(&service, &experiment).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_bisect_budget_cancellation_and_unfilterable_config() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({ "mode": "bisect", "plugins": plugin_list(), "confirm_trusted": true }),
    )
    .await?;
    let experiment = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let steps: Value = serde_json::from_str(BISECT_STEPS)?;

    // Budget exhausted: undecided, with the tested sets.
    let small = call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "start", "experiment_id": experiment, "steps": steps, "budget": 6 }),
    )
    .await?;
    let small_id = small["data"]["bisect_id"].as_str().unwrap().to_string();
    let job = bisect_until_done(&service, &small_id).await?;
    assert_eq!(job["result"]["status"], json!("inconclusive"));
    assert_eq!(job["result"]["reason"], json!("budget_exhausted"));
    assert_eq!(job["result"]["trials_run"], json!(6));
    assert!(!array(&job["result"]["tested_sets"]).is_empty());

    // Cancellation stops the search and keeps the trials run so far.
    let cancelled = call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "start", "experiment_id": experiment, "steps": steps }),
    )
    .await?;
    let cancelled_id = cancelled["data"]["bisect_id"].as_str().unwrap().to_string();
    call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "cancel", "bisect_id": cancelled_id }),
    )
    .await?;
    let job = bisect_until_done(&service, &cancelled_id).await?;
    assert_eq!(job["status"], json!("cancelled"));
    assert_eq!(job["result"]["status"], json!("cancelled"));
    assert!(job["result"]["trials_run"].as_u64().unwrap() < 9);

    // A plugin list that cannot be turned into trials is undecided.
    let unfilterable = call(
        &service,
        "debug_bisect_plugins",
        json!({
            "action": "start",
            "experiment_id": experiment,
            "steps": steps,
            "plugins": [{ "name": "ghost", "dir": "/definitely/missing/plugin" }]
        }),
    )
    .await?;
    let unfilterable_id = unfilterable["data"]["bisect_id"]
        .as_str()
        .unwrap()
        .to_string();
    let job = bisect_until_done(&service, &unfilterable_id).await?;
    assert_eq!(job["result"]["status"], json!("inconclusive"));
    assert_eq!(job["result"]["reason"], json!("baseline_invalid"));
    assert!(
        job["result"]["invalid_trials"][0]
            .as_str()
            .unwrap()
            .contains("experiment did not start")
    );

    // A search without an assertion is refused.
    let no_assertion = call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "start", "experiment_id": experiment, "steps": [] }),
    )
    .await;
    assert!(no_assertion.unwrap_err().contains("assert"));

    destroy(&service, &experiment).await?;
    service.cancel().await?;
    Ok(())
}
