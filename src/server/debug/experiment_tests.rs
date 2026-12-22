//! MCP tests for isolated experiments: sandbox, replay, health, profile and
//! bisect. Every instance is a child process owned by the server.

#![allow(clippy::await_holding_lock)]

use std::time::{Duration, Instant};

use rmcp::serde_json::{Value, json};
use tracing_test::traced_test;

use super::profile::{ProfileOptions, run_profile};
use super::replay::Step;
use super::sandbox::{Sandbox, SandboxMode, SandboxSpec, UiBackend, copy_tree};
use super::test_support::*;

async fn create(service: &Mcp, arguments: Value) -> Result<Value, ToolError> {
    let mut arguments = arguments;
    arguments["action"] = json!("create");
    // Successful confirmed creates now follow the client flow: fetch the plan,
    // then send both `confirm_trusted` and the plan digest. Refusal tests that
    // need a missing or mismatched field call the tool directly.
    if arguments.get("confirm_trusted") == Some(&json!(true))
        && arguments.get("trust_digest").is_none()
    {
        let mut plan_arguments = arguments.clone();
        plan_arguments["action"] = json!("plan");
        if let Ok(plan) = call(service, "debug_sandbox", plan_arguments).await
            && let Some(digest) = plan["data"]["plan"]["trust_digest"].as_str()
        {
            arguments["trust_digest"] = json!(digest);
        }
    }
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

    // Prove the detection method sees a running child and its exit.
    let mut probe = std::process::Command::new("sleep").arg("5").spawn()?;
    assert!(
        process_exists(probe.id())?,
        "detector must find a running child"
    );
    let _ = probe.kill();
    let _ = probe.wait();
    assert!(
        !process_exists(probe.id())?,
        "detector must see the child exit"
    );

    let mut experiments = Vec::new();
    for (name, arguments) in modes {
        let created = create(&service, arguments).await?;
        let id = created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(created["data"]["status"], json!("ready"));
        assert_eq!(created["data"]["plan"]["mode"], json!(name));
        let pid = created["data"]["pid"].as_u64().unwrap() as u32;
        assert!(pid > 0);
        let private_root = created["data"]["private_root"]
            .as_str()
            .expect("private root reported")
            .to_string();
        assert!(
            process_exists(pid)?,
            "experiment {name} pid {pid} must be running"
        );
        assert!(
            std::path::Path::new(&private_root).is_dir(),
            "experiment {name} private directory must exist"
        );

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
                assert!(first.ends_with("plugins/plugin-0"), "{first}");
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
        experiments.push((name, id, pid, private_root));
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

    for (name, id, pid, private_root) in &experiments {
        let closed = destroy(&service, id).await?;
        assert_eq!(closed["data"]["status"], json!("closed"), "{name}");
        assert_eq!(closed["data"]["cleanup"]["process_reaped"], json!(true));
        assert_eq!(closed["data"]["cleanup"]["directory_removed"], json!(true));
        assert!(
            !process_exists(*pid)?,
            "experiment {name} pid {pid} still exists"
        );
        assert!(
            !std::path::Path::new(private_root).exists(),
            "experiment {name} private directory was not removed"
        );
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
    let dirs_before = private_dirs()?;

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
    assert!(
        processes_with("nvim-mcp-dbg-")?.is_empty(),
        "the failed launch left an nvim process behind"
    );

    // A configuration that hangs during start-up.
    let hang = token_dir("hang");
    std::fs::write(hang.path().join("init.lua"), BUSY_INIT)?;
    let timed_out = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": hang.path(),
            "confirm_trusted": true,
            "startup_timeout_ms": 1000
        }),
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
    assert!(
        processes_with("nvim-mcp-dbg-")?.is_empty(),
        "the hanging launch left an nvim process behind"
    );

    // No directory was left behind; an earlier test may still be cleaning up.
    assert!(private_dirs()? <= dirs_before, "private directories leaked");
    let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    assert!(array(&listed["data"]["experiments"]).is_empty());

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_cancellation_reaps_the_child() -> TestResult {
    let _serial = serial();
    let dirs_before = private_dirs()?;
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
    assert!(
        processes_with("nvim-mcp-dbg-")?.is_empty(),
        "the cancelled launch left an nvim process behind"
    );
    // No directory was left behind; an earlier test may still be cleaning up.
    assert!(private_dirs()? <= dirs_before, "private directories leaked");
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
    assert!(
        processes_with("nvim-mcp-dbg-")?.is_empty(),
        "the refused launch left an nvim process behind"
    );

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
        "query": { "probe": "option", "params": { "name": "softtabstop" } },
        "path": "value",
        "op": "eq",
        "value": 1,
        "message": "one save must run one callback"
    },
    {
        "type": "assert",
        "query": { "probe": "option", "params": { "name": "softtabstop" } },
        "path": "value",
        "op": "eq",
        "value": 1,
        "message": "later step ran"
    }
]"#;

const FIXED_CONFIG: &str = r#"
vim.g.replay_fixture = true
vim.bo.softtabstop = 0
local group = vim.api.nvim_create_augroup("ReplayFixture", { clear = true })
vim.api.nvim_create_autocmd("BufWritePre", {
    group = group,
    pattern = "*",
    callback = function()
        vim.bo.softtabstop = (vim.bo.softtabstop or 0) + 1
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

    // The step after the failed assertion never ran (the run has 3 steps,
    // not the 4 steps of the complete list).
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
async fn test_debug_sandbox_confirmation_is_bound_to_plan_digest() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let config = fixture("debug/config");

    let plan = call(
        &service,
        "debug_sandbox",
        json!({ "action": "plan", "mode": "user_config", "config_path": config }),
    )
    .await?;
    let planned = plan["data"]["plan"].clone();
    assert_eq!(planned["requires_confirmation"], json!(true));
    let digest = planned["trust_digest"].as_str().unwrap().to_string();

    let dirs_before = private_dirs()?;
    let refusals = [
        // Missing both fields.
        json!({ "action": "create", "mode": "user_config", "config_path": config }),
        // Boolean only.
        json!({
            "action": "create", "mode": "user_config", "config_path": config,
            "confirm_trusted": true
        }),
        // Digest only.
        json!({
            "action": "create", "mode": "user_config", "config_path": config,
            "trust_digest": digest
        }),
        // Mismatched digest.
        json!({
            "action": "create", "mode": "user_config", "config_path": config,
            "confirm_trusted": true, "trust_digest": "not-the-digest"
        }),
        // Same digest but network flipped in the new request.
        json!({
            "action": "create", "mode": "user_config", "config_path": config,
            "confirm_trusted": true, "trust_digest": digest, "allow_network": true
        }),
    ];
    for (index, arguments) in refusals.into_iter().enumerate() {
        let err = call(&service, "debug_sandbox", arguments)
            .await
            .expect_err(&format!("refusal {index} must be denied"));
        let data = err.data.as_ref().expect("structured refusal");
        assert_eq!(data["error_type"], json!("confirmation_required"));
        let new_plan = &data["plan"];
        assert!(new_plan["trust_digest"].is_string());
        if index == 4 {
            assert_ne!(new_plan["trust_digest"], json!(digest));
        }
        let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
        assert!(
            array(&listed["data"]["experiments"]).is_empty(),
            "refusal {index} must not register an experiment"
        );
    }
    assert!(
        processes_with("nvim-mcp-dbg-")?.is_empty(),
        "refusals must not start a child"
    );
    assert!(
        private_dirs()? <= dirs_before,
        "refusals must not create dirs"
    );

    // An invalid plan is a parameter error even when both fields are present.
    let invalid = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "create",
            "mode": "user_config",
            "config_path": "/definitely/missing/init.lua",
            "confirm_trusted": true,
            "trust_digest": digest
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        invalid
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("invalid_params")),
        "invalid plans are not confirmation errors: {invalid}"
    );

    // Copy/link switch changes the digest and needs a new confirmation.
    let custom_args = json!({
        "action": "plan",
        "mode": "custom",
        "config_path": fixture("debug/replay/init.lua"),
        "plugin_dirs": [fixture("debug/plugins/bisect/plugin-a")],
        "plugin_source": "copy"
    });
    let custom_plan = call(&service, "debug_sandbox", custom_args).await?;
    let custom_digest = custom_plan["data"]["plan"]["trust_digest"]
        .as_str()
        .unwrap()
        .to_string();
    let switched = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "create",
            "mode": "custom",
            "config_path": fixture("debug/replay/init.lua"),
            "plugin_dirs": [fixture("debug/plugins/bisect/plugin-a")],
            "plugin_source": "link",
            "confirm_trusted": true,
            "trust_digest": custom_digest
        }),
    )
    .await
    .unwrap_err();
    let switched_data = switched.data.as_ref().unwrap();
    assert_eq!(switched_data["error_type"], json!("confirmation_required"));
    assert_ne!(
        switched_data["plan"]["trust_digest"].as_str().unwrap(),
        custom_digest
    );

    // Correct confirmation succeeds, and derived actions reuse it.
    let created = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "create",
            "mode": "user_config",
            "config_path": config,
            "confirm_trusted": true,
            "trust_digest": digest
        }),
    )
    .await?;
    assert_eq!(created["data"]["status"], json!("ready"));
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    assert_eq!(array(&listed["data"]["experiments"]).len(), 1);

    let health = call(
        &service,
        "debug_check_health",
        json!({ "experiment_id": id, "component": "vim.lsp" }),
    )
    .await?;
    assert_eq!(health["data"]["status"], json!("checked"));

    // A direct checkhealth without a confirmed experiment asks to create or
    // recreate one.
    let direct = call(
        &service,
        "debug_check_health",
        json!({ "mode": "user_config", "config_path": config, "component": "vim.lsp" }),
    )
    .await
    .unwrap_err();
    let direct_data = direct.data.as_ref().unwrap();
    assert_eq!(direct_data["error_type"], json!("confirmation_required"));
    assert_eq!(
        direct_data["suggested_action"],
        json!("recreate_experiment")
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
    { "type": "trigger", "event": "BufWritePre" }
]"#;

#[tokio::test]
#[traced_test]
async fn test_debug_profile_measures_startup_callbacks_and_lua() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": fixture("debug/ae2"),
            "confirm_trusted": true
        }),
    )
    .await?;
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
    assert_eq!(step_status(&runs[0]["steps"], 0), "ok");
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
    let dirs_before = private_dirs()?;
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
    assert!(
        processes_with("nvim-mcp-dbg-")?.is_empty(),
        "the cancelled profile left an nvim process behind"
    );
    // No directory was left behind; an earlier test may still be cleaning up.
    assert!(private_dirs()? <= dirs_before, "private directories leaked");
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_profile_attributes_startup_scripts_for_copy_and_link() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    let link_root = token_dir("profile-link-startup");
    let plugin_one = link_root.path().join("plugin-1");
    let plugin_ten = link_root.path().join("plugin-10");
    for (dir, marker) in [(&plugin_one, "one"), (&plugin_ten, "ten")] {
        std::fs::create_dir_all(dir.join("plugin"))?;
        std::fs::write(
            dir.join("plugin").join("startup.lua"),
            format!("vim.g.profile_{marker} = true"),
        )?;
    }

    // Link mode: real sibling paths plugin-1 / plugin-10 must not cross-match.
    let linked = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [plugin_one, plugin_ten],
            "plugin_source": "link",
            "confirm_trusted": true
        }),
    )
    .await?;
    let linked_id = linked["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let report = call(
        &service,
        "debug_profile",
        json!({
            "experiment_id": linked_id,
            "measures": ["startup"],
            "samples": 1
        }),
    )
    .await?;
    let startup = &report["data"]["runs"][0]["startup"];
    assert_eq!(startup["parsed"], json!(true), "{startup}");
    let entries = array(&startup["entries"]);
    let one_entries: Vec<_> = entries
        .iter()
        .filter(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|name| name.contains("/plugin-1/plugin/startup.lua"))
        })
        .collect();
    let ten_entries: Vec<_> = entries
        .iter()
        .filter(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|name| name.contains("/plugin-10/plugin/startup.lua"))
        })
        .collect();
    assert!(
        !one_entries.is_empty(),
        "plugin-1 script missing: {entries:?}"
    );
    assert!(
        !ten_entries.is_empty(),
        "plugin-10 script missing: {entries:?}"
    );
    assert!(
        one_entries
            .iter()
            .all(|entry| entry["plugin"] == json!("plugin-1")),
        "{one_entries:?}"
    );
    assert!(
        ten_entries
            .iter()
            .all(|entry| entry["plugin"] == json!("plugin-10")),
        "{ten_entries:?}"
    );
    // Unknown internal events stay in the unknown bucket.
    let by_plugin = startup["by_plugin"].as_object().unwrap();
    assert_eq!(by_plugin["unknown"]["source"], json!("unknown"));
    assert_eq!(by_plugin["plugin-1"]["source"], json!("observed"));
    assert_eq!(by_plugin["plugin-10"]["source"], json!("observed"));
    let entries_sum: f64 = entries
        .iter()
        .map(|entry| entry["self_ms"].as_f64().unwrap())
        .sum();
    let self_total = startup["self_total_ms"].as_f64().unwrap();
    assert!(
        (entries_sum - self_total).abs() < 0.002,
        "entries sum {entries_sum} != self_total_ms {self_total}"
    );
    let plugin_sum: f64 = by_plugin
        .values()
        .map(|entry| entry["self_ms"].as_f64().unwrap())
        .sum();
    assert!(
        (plugin_sum - self_total).abs() < 0.01,
        "by_plugin sum {plugin_sum} != self_total_ms {self_total}"
    );
    destroy(&service, &linked_id).await?;

    // Copy mode: the copied destination path still maps back to the source
    // plugin label in plugin_roots.
    let copied = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [plugin_one],
            "plugin_source": "copy",
            "confirm_trusted": true
        }),
    )
    .await?;
    let copied_id = copied["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let report = call(
        &service,
        "debug_profile",
        json!({
            "experiment_id": copied_id,
            "measures": ["startup"],
            "samples": 1
        }),
    )
    .await?;
    let startup = &report["data"]["runs"][0]["startup"];
    let entries = array(&startup["entries"]);
    let copied_entries: Vec<_> = entries
        .iter()
        .filter(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|name| name.ends_with("/plugin/startup.lua"))
        })
        .collect();
    assert!(
        !copied_entries.is_empty(),
        "copied script missing: {entries:?}"
    );
    assert!(
        copied_entries
            .iter()
            .all(|entry| entry["plugin"] == json!("plugin-1")),
        "{copied_entries:?}"
    );
    assert_eq!(
        startup["by_plugin"]["plugin-1"]["source"],
        json!("observed")
    );
    destroy(&service, &copied_id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_profile_rejects_invalid_samples_without_starting() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let dirs_before = private_dirs()?;
    let created = create(&service, json!({ "mode": "clean" })).await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let dirs_after = private_dirs()?;
    let pids_after = processes_with("nvim-mcp-dbg-")?;

    for samples in [0usize, 11] {
        let error = call(
            &service,
            "debug_profile",
            json!({
                "experiment_id": id,
                "measures": ["startup"],
                "samples": samples
            }),
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("samples must be between 1 and 10"),
            "{error}"
        );
        assert!(
            private_dirs()? <= dirs_after,
            "invalid samples started an instance directory"
        );
        let mut pids_now = processes_with("nvim-mcp-dbg-")?;
        let mut pids_baseline = pids_after.clone();
        pids_now.sort();
        pids_baseline.sort();
        assert_eq!(pids_now, pids_baseline, "invalid samples started a process");
    }

    // Omitted samples uses the default, and both bounds start that many.
    let defaulted = call(
        &service,
        "debug_profile",
        json!({ "experiment_id": id, "measures": ["startup"] }),
    )
    .await?;
    assert_eq!(defaulted["data"]["instances"], json!(3));
    let lower = call(
        &service,
        "debug_profile",
        json!({ "experiment_id": id, "measures": ["startup"], "samples": 1 }),
    )
    .await?;
    assert_eq!(lower["data"]["instances"], json!(1));
    let upper = call(
        &service,
        "debug_profile",
        json!({ "experiment_id": id, "measures": ["startup"], "samples": 10 }),
    )
    .await?;
    assert_eq!(upper["data"]["instances"], json!(10));

    destroy(&service, &id).await?;
    assert!(
        private_dirs()? <= dirs_before,
        "profile leaked private directories"
    );
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_bisect_rejects_invalid_budget_without_starting() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let dirs_before = private_dirs()?;
    let pids_before = processes_with("nvim-mcp-dbg-")?;
    let created = create(
        &service,
        json!({ "mode": "bisect", "plugins": plugin_list(), "confirm_trusted": true }),
    )
    .await?;
    let experiment = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let dirs_after = private_dirs()?;
    let pids_after = processes_with("nvim-mcp-dbg-")?;
    let steps: Value = serde_json::from_str(BISECT_STEPS)?;

    for budget in [3usize, 513] {
        let error = call(
            &service,
            "debug_bisect_plugins",
            json!({
                "action": "start",
                "experiment_id": experiment,
                "steps": steps,
                "budget": budget
            }),
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("budget must be between 4 and 512"),
            "{error}"
        );
        assert!(
            private_dirs()? <= dirs_after,
            "invalid budget created a dir"
        );
        let mut pids_now = processes_with("nvim-mcp-dbg-")?;
        let mut pids_baseline = pids_after.clone();
        pids_now.sort();
        pids_baseline.sort();
        assert_eq!(pids_now, pids_baseline, "invalid budget started a process");
    }

    for budget in [4usize, 512] {
        let started = call(
            &service,
            "debug_bisect_plugins",
            json!({
                "action": "start",
                "experiment_id": experiment,
                "steps": steps,
                "budget": budget
            }),
        )
        .await?;
        assert_eq!(started["data"]["budget"], json!(budget));
        let bisect_id = started["data"]["bisect_id"].as_str().unwrap().to_string();
        call(
            &service,
            "debug_bisect_plugins",
            json!({ "action": "cancel", "bisect_id": bisect_id }),
        )
        .await?;
        let job = bisect_until_done(&service, &bisect_id).await?;
        assert!(
            matches!(job["status"].as_str(), Some("done") | Some("cancelled")),
            "{job}"
        );
    }

    destroy(&service, &experiment).await?;
    assert!(
        private_dirs()? <= dirs_before,
        "bisect test leaked private directories"
    );
    let mut pids_now = processes_with("nvim-mcp-dbg-")?;
    let mut pids_baseline = pids_before;
    pids_now.sort();
    pids_baseline.sort();
    assert_eq!(pids_now, pids_baseline, "bisect test left processes behind");
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_bisect_cancel_reaps_trial_processes() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let dirs_before = private_dirs()?;
    let pids_before = processes_with("nvim-mcp-dbg-")?;
    let created = create(
        &service,
        json!({ "mode": "bisect", "plugins": plugin_list(), "confirm_trusted": true }),
    )
    .await?;
    let experiment = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pids_with_experiment = processes_with("nvim-mcp-dbg-")?;
    let slow_steps = json!([
        { "type": "wait", "condition": "vim.g.never_true", "timeout_ms": 30000 },
        {
            "type": "assert",
            "query": { "probe": "option", "params": { "name": "tabstop" } },
            "path": "value",
            "op": "eq",
            "value": 8
        }
    ]);
    let started = call(
        &service,
        "debug_bisect_plugins",
        json!({
            "action": "start",
            "experiment_id": experiment,
            "steps": slow_steps,
            "budget": 32
        }),
    )
    .await?;
    let bisect_id = started["data"]["bisect_id"].as_str().unwrap().to_string();

    // Wait until a trial sandbox is actually running before cancelling.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let pids = processes_with("nvim-mcp-dbg-")?;
        if pids.len() > pids_with_experiment.len() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("bisect trial did not start a process: {pids:?}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "cancel", "bisect_id": bisect_id }),
    )
    .await?;
    let job = bisect_until_done(&service, &bisect_id).await?;
    assert!(
        matches!(job["status"].as_str(), Some("cancelled") | Some("done")),
        "{job}"
    );
    destroy(&service, &experiment).await?;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let pids = processes_with("nvim-mcp-dbg-")?;
        if pids.is_empty() || pids.len() <= pids_before.len() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("cancelled bisect left processes behind: {pids:?}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        private_dirs()? <= dirs_before,
        "cancelled bisect leaked dirs"
    );
    service.cancel().await?;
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
    {
        "type": "assert",
        "query": { "probe": "option", "params": { "name": "tabstop" } },
        "path": "value",
        "op": "eq",
        "value": 8,
        "message": "a and b conflict"
    }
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

    // An invalid plan is rejected as a parameter error; a boolean alone can
    // no longer start a search with a missing plugin directory.
    let invalid_plan = call(
        &service,
        "debug_bisect_plugins",
        json!({
            "action": "start",
            "experiment_id": experiment,
            "steps": steps,
            "plugins": [{ "name": "ghost", "dir": "/definitely/missing/plugin" }],
            "confirm_trusted": true,
            "trust_digest": "anything"
        }),
    )
    .await
    .unwrap_err();
    assert!(invalid_plan.contains("cannot resolve"), "{invalid_plan}");
    assert_eq!(
        invalid_plan
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("invalid_params")),
        "invalid plans are parameter errors, not confirmation requests"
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

// =============================================================================
// Review follow-up regression tests
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_rejects_path_like_plugin_names_and_special_dirs() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    let sentinel_dir = token_dir("plan-sentinel");
    let sentinel = sentinel_dir.path().join("sentinel.txt");
    std::fs::write(&sentinel, "unchanged")?;

    // A plugin name that tries to leave the private directory is refused.
    let refused = create(
        &service,
        json!({
            "mode": "bisect",
            "plugins": [{
                "name": "../../outside",
                "dir": fixture("debug/plugins/bisect/plugin-a")
            }],
            "confirm_trusted": true
        }),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("invalid plugin name"), "{refused}");
    assert_eq!(std::fs::read_to_string(&sentinel)?, "unchanged");

    // A custom plugin directory whose name has shell/Ex metacharacters is
    // copied under a generated directory ID; no Ex command is built from it.
    let plugin_root = token_dir("special-plugin");
    let special = plugin_root.path().join("evil;touch PWNED");
    std::fs::create_dir_all(special.join("plugin"))?;
    std::fs::write(
        special.join("plugin").join("safe.lua"),
        "vim.g.special_plugin_loaded = true",
    )?;
    let config = token_dir("special-config");
    std::fs::write(
        config.path().join("init.lua"),
        "vim.g.special_config_loaded = true",
    )?;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "config_path": config.path().join("init.lua"),
            "plugin_dirs": [special],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let private_root = created["data"]["private_root"]
        .as_str()
        .unwrap()
        .to_string();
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
    assert!(first.ends_with("plugins/plugin-0"), "{first}");
    assert!(
        !std::path::Path::new(&private_root)
            .join("work")
            .join("PWNED")
            .exists(),
        "metacharacters must not reach an Ex command"
    );
    let loaded = run(
        &service,
        &id,
        json!([{ "type": "query", "probe": "option", "params": { "name": "tabstop" } }]),
    )
    .await?;
    assert_eq!(step_status(&loaded["data"]["run"], 0), "ok");
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_bisect_requires_confirmation_when_configuration_changes() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let steps: Value = serde_json::from_str(BISECT_STEPS)?;

    for mode in ["clean", "minimal"] {
        let created = create(&service, json!({ "mode": mode })).await?;
        let id = created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();
        let refused = call(
            &service,
            "debug_bisect_plugins",
            json!({
                "action": "start",
                "experiment_id": id,
                "plugins": plugin_list(),
                "steps": steps
            }),
        )
        .await
        .unwrap_err();
        assert!(refused.contains("confirm_trusted"), "{refused}");
        assert_eq!(
            refused.data.as_ref().unwrap()["error_type"],
            json!("confirmation_required")
        );

        let plan = refused.data.as_ref().unwrap()["plan"].clone();
        assert_eq!(plan["requires_confirmation"], json!(true));
        let digest = plan["trust_digest"].as_str().unwrap().to_string();

        // The boolean alone and the digest alone are both refused.
        for partial in [
            json!({
                "action": "start",
                "experiment_id": id,
                "plugins": plugin_list(),
                "steps": steps,
                "confirm_trusted": true
            }),
            json!({
                "action": "start",
                "experiment_id": id,
                "plugins": plugin_list(),
                "steps": steps,
                "trust_digest": digest
            }),
        ] {
            let partial_err = call(&service, "debug_bisect_plugins", partial)
                .await
                .unwrap_err();
            assert_eq!(
                partial_err.data.as_ref().unwrap()["error_type"],
                json!("confirmation_required")
            );
        }

        let confirmed = call(
            &service,
            "debug_bisect_plugins",
            json!({
                "action": "start",
                "experiment_id": id,
                "plugins": plugin_list(),
                "steps": steps,
                "confirm_trusted": true,
                "trust_digest": digest
            }),
        )
        .await?;
        let bisect_id = confirmed["data"]["bisect_id"].as_str().unwrap().to_string();
        call(
            &service,
            "debug_bisect_plugins",
            json!({ "action": "cancel", "bisect_id": bisect_id }),
        )
        .await?;
        destroy(&service, &id).await?;
    }

    // A confirmed experiment can be started with its original list, but a
    // replaced list needs a new confirmation.
    let created = create(
        &service,
        json!({ "mode": "bisect", "plugins": plugin_list(), "confirm_trusted": true }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let changed = call(
        &service,
        "debug_bisect_plugins",
        json!({
            "action": "start",
            "experiment_id": id,
            "plugins": [
                { "name": "plugin_a", "dir": fixture("debug/plugins/bisect/plugin-a"), "module": "plugin_a" },
                { "name": "plugin_b", "dir": fixture("debug/plugins/bisect/plugin-b"), "module": "plugin_b" }
            ],
            "steps": steps
        }),
    )
    .await
    .unwrap_err();
    assert!(changed.contains("confirm_trusted"), "{changed}");
    assert_eq!(
        changed.data.as_ref().unwrap()["error_type"],
        json!("confirmation_required")
    );
    let new_plan = changed.data.as_ref().unwrap()["plan"].clone();
    let digest = new_plan["trust_digest"].as_str().unwrap().to_string();
    assert_ne!(
        digest,
        created["data"]["plan"]["trust_digest"].as_str().unwrap(),
        "a changed plugin list must produce a new digest"
    );
    // Repeating the old digest with the boolean is still refused.
    let stale = call(
        &service,
        "debug_bisect_plugins",
        json!({
            "action": "start",
            "experiment_id": id,
            "plugins": [
                { "name": "plugin_a", "dir": fixture("debug/plugins/bisect/plugin-a"), "module": "plugin_a" },
                { "name": "plugin_b", "dir": fixture("debug/plugins/bisect/plugin-b"), "module": "plugin_b" }
            ],
            "steps": steps,
            "confirm_trusted": true,
            "trust_digest": created["data"]["plan"]["trust_digest"]
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        stale.data.as_ref().unwrap()["error_type"],
        json!("confirmation_required")
    );
    // Confirming the full new plan starts this search only.
    let started = call(
        &service,
        "debug_bisect_plugins",
        json!({
            "action": "start",
            "experiment_id": id,
            "plugins": [
                { "name": "plugin_a", "dir": fixture("debug/plugins/bisect/plugin-a"), "module": "plugin_a" },
                { "name": "plugin_b", "dir": fixture("debug/plugins/bisect/plugin-b"), "module": "plugin_b" }
            ],
            "steps": steps,
            "confirm_trusted": true,
            "trust_digest": digest
        }),
    )
    .await?;
    let bisect_id = started["data"]["bisect_id"].as_str().unwrap().to_string();
    call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "cancel", "bisect_id": bisect_id }),
    )
    .await?;
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_sandbox_compare_rejects_same_experiment_without_deadlock() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let first = create(&service, json!({ "mode": "clean" })).await?;
    let a = first["data"]["experiment_id"].as_str().unwrap().to_string();
    let second = create(&service, json!({ "mode": "clean" })).await?;
    let b = second["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let same = tokio::time::timeout(
        Duration::from_secs(5),
        call(
            &service,
            "debug_sandbox",
            json!({
                "action": "compare",
                "experiment_id": a,
                "other_experiment_id": a,
                "steps": []
            }),
        ),
    )
    .await
    .expect("compare with the same ID must not block");
    assert!(same.unwrap_err().contains("two different experiments"));

    // Reverse concurrent comparisons still complete (stable lock order).
    let forward = call(
        &service,
        "debug_sandbox",
        json!({ "action": "compare", "experiment_id": a, "other_experiment_id": b, "steps": [] }),
    );
    let reverse = call(
        &service,
        "debug_sandbox",
        json!({ "action": "compare", "experiment_id": b, "other_experiment_id": a, "steps": [] }),
    );
    let (left, right) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(forward, reverse)
    })
    .await
    .expect("concurrent compares must not deadlock");
    assert!(left.is_ok());
    assert!(right.is_ok());

    destroy(&service, &a).await?;
    destroy(&service, &b).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_destroy_cancellation_when_exit_is_in_progress_reaps_child() -> TestResult {
    let _serial = serial();
    let dir = token_dir("destroy-cancel");
    std::fs::write(
        dir.path().join("init.lua"),
        "vim.api.nvim_create_autocmd('VimLeavePre', { callback = function() vim.wait(4000) end })",
    )?;
    let spec = SandboxSpec {
        mode: Some(SandboxMode::UserConfig),
        config_path: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let mut sandbox = Sandbox::create("destroy-cancel", &spec, &Default::default())
        .await
        .map_err(|e| format!("sandbox did not start: {e}"))?;
    let pid = sandbox.pid;
    let root = sandbox.root_path().unwrap().to_path_buf();
    assert!(
        process_exists(pid)?,
        "the child must be running before destroy"
    );

    let cancelled = tokio::time::timeout(Duration::from_millis(300), sandbox.destroy()).await;
    assert!(
        cancelled.is_err(),
        "destroy must still be waiting for the slow exit"
    );
    assert!(
        process_exists(pid)?,
        "the child handle must stay owned by the sandbox after cancellation"
    );

    drop(sandbox);
    assert!(
        !process_exists(pid)?,
        "dropping the sandbox must reap the child"
    );
    assert!(
        !root.exists(),
        "dropping the sandbox must remove its directory"
    );
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_replay_open_rejects_files_outside_the_experiment() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(&service, json!({ "mode": "clean" })).await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    for path in ["/etc/passwd", "../../etc/passwd"] {
        let answer = run(&service, &id, json!([{ "type": "open", "path": path }])).await?;
        assert_eq!(step_status(&answer["data"]["run"], 0), "error", "{answer}");
        let message = answer["data"]["run"]["steps"][0]["message"]
            .as_str()
            .unwrap_or("");
        assert!(
            message.contains("outside the experiment") || message.contains("not readable"),
            "{message}"
        );
    }

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_bisect_reports_plugin_load_errors_as_invalid() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let plugin_root = token_dir("broken-plugin");
    let plugin_dir = plugin_root.path().join("broken");
    std::fs::create_dir_all(plugin_dir.join("lua"))?;
    std::fs::write(
        plugin_dir.join("lua").join("broken.lua"),
        "error('broken module during load')",
    )?;
    let created = create(
        &service,
        json!({
            "mode": "bisect",
            "plugins": [{ "name": "broken", "dir": plugin_dir, "module": "broken" }],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let steps: Value = serde_json::from_str(BISECT_STEPS)?;
    let started = call(
        &service,
        "debug_bisect_plugins",
        json!({ "action": "start", "experiment_id": id, "steps": steps }),
    )
    .await?;
    let bisect_id = started["data"]["bisect_id"].as_str().unwrap().to_string();
    let job = bisect_until_done(&service, &bisect_id).await?;
    assert_eq!(job["result"]["status"], json!("inconclusive"), "{job}");
    assert_eq!(job["result"]["reason"], json!("baseline_invalid"), "{job}");
    let invalid = array(&job["result"]["invalid_trials"]);
    assert!(
        invalid
            .iter()
            .any(|reason| reason.as_str().unwrap_or("").contains("plugin load failed")),
        "{job}"
    );
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_instrumentation_keeps_same_function_registrations_separate() -> TestResult {
    let _serial = serial();
    let dir = token_dir("instrument-events");
    let script = dir.path().join("report.lua");
    std::fs::write(
        &script,
        r#"
            local chunk = assert(loadfile(os.getenv("PROFILE_LUA")))
            vim.api.nvim_create_augroup("BothEvents", { clear = true })
            local function shared()
                vim.g.shared_calls = (vim.g.shared_calls or 0) + 1
            end
            vim.api.nvim_create_autocmd("BufWritePre", { group = "BothEvents", pattern = "*", callback = shared })
            vim.api.nvim_create_autocmd("BufWritePost", { group = "BothEvents", pattern = "*", callback = shared })
            vim.api.nvim_exec_autocmds("BufWritePre", { pattern = "*" })
            vim.api.nvim_exec_autocmds("BufWritePost", { pattern = "*" })
            local report = chunk('{"op":"report"}')
            io.stdout:write(vim.json.encode(report.data))
        "#,
    )?;
    let lua_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server/lua/debug");
    let output = std::process::Command::new(crate::test_utils::nvim_path())
        .args([
            "--headless",
            "-n",
            "-i",
            "NONE",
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
    let callbacks: Vec<Value> = array(&data["callbacks"])
        .iter()
        .filter(|record| record["group"] == json!("BothEvents"))
        .cloned()
        .collect();
    assert_eq!(callbacks.len(), 2, "{callbacks:?}");
    let pre = find(&callbacks, |record| record["event"] == json!("BufWritePre"));
    let post = find(&callbacks, |record| {
        record["event"] == json!("BufWritePost")
    });
    assert_eq!(pre["count"], json!(1));
    assert_eq!(post["count"], json!(1));
    assert_ne!(pre["id"], post["id"]);
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_profile_attributes_callbacks_to_plugins() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let plugin_root = token_dir("profile-plugin");
    let plugin_dir = plugin_root.path().join("attributed-plugin");
    std::fs::create_dir_all(plugin_dir.join("plugin"))?;
    std::fs::write(
        plugin_dir.join("plugin").join("callback.lua"),
        "vim.api.nvim_create_augroup('AttributedPlugin', { clear = true }); vim.api.nvim_create_autocmd('BufWritePre', { group = 'AttributedPlugin', pattern = '*', callback = function() vim.g.attributed = true end })",
    )?;
    let config = token_dir("profile-plugin-config");
    std::fs::write(config.path().join("init.lua"), "vim.bo.softtabstop = 0")?;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "config_path": config.path().join("init.lua"),
            "plugin_dirs": [plugin_dir],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let report = call(
        &service,
        "debug_profile",
        json!({
            "experiment_id": id,
            "measures": ["startup", "callbacks"],
            "samples": 1,
            "steps": [{ "type": "trigger", "event": "BufWritePre" }]
        }),
    )
    .await?;
    let callbacks = array(&report["data"]["runs"][0]["callbacks"]);
    let attributed = find(callbacks, |record| {
        record["group"] == json!("AttributedPlugin")
    });
    assert_eq!(
        attributed["plugin"],
        json!("attributed-plugin"),
        "{attributed}"
    );
    assert_eq!(attributed["count"], json!(1));
    let by_plugin = array(&report["data"]["callbacks_by_plugin"]);
    let entry = find(by_plugin, |entry| {
        entry["plugin"] == json!("attributed-plugin")
    });
    assert_eq!(entry["count"], json!(1));
    assert_eq!(entry["source"], json!("observed"));
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U1: sandbox environment fidelity, network boundary, startup timeout and TTL
// =============================================================================

async fn list_experiments(service: &Mcp) -> Result<Vec<Value>, ToolError> {
    let listed = call(service, "debug_sandbox", json!({ "action": "list" })).await?;
    Ok(listed["data"]["experiments"]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

#[tokio::test]
#[traced_test]
async fn test_sandbox_seeds_host_data_and_reports_network_boundary() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let seed = fixture("debug/data-seed");

    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "user_config",
            "config_path": fixture("debug/user-lazy"),
            "seed_data_from": seed
        }),
    )
    .await?;
    let plan = &plan["data"]["plan"];
    assert_eq!(plan["network_allowed"], json!(false));
    assert!(
        plan["network_boundary"]
            .as_str()
            .unwrap()
            .contains("best-effort offline")
    );
    assert_eq!(plan["plugins"]["detected"], json!(2));
    assert_eq!(plan["plugins"]["missing"], json!(["missing-plugin"]));
    let sources = array(&plan["data_sources"]);
    assert!(sources.iter().any(|s| s["kind"] == json!("seed_copy")));
    assert!(
        plan["seed_data_from"]
            .as_str()
            .unwrap()
            .ends_with("debug/data-seed")
    );
    assert!(
        plan["risks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("missing-plugin")),
        "{plan}"
    );

    let created = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": fixture("debug/user-lazy"),
            "seed_data_from": seed,
            "confirm_trusted": true
        }),
    )
    .await?;
    assert_eq!(created["data"]["network_allowed"], json!(false));
    assert_eq!(created["data"]["plan"]["plugins"]["detected"], json!(2));
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // The copied data directory is private and its plugin loads offline.
    let run = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "return vim.g.user_lazy_plugin_loaded" },
            { "type": "lua", "code": "return vim.fn.stdpath('data')" }
        ]),
    )
    .await?;
    assert_eq!(step_status(&run["data"]["run"], 0), "ok");
    assert_eq!(
        run["data"]["run"]["steps"][0]["result"]["returned"],
        json!("seed-a")
    );
    let data_path = run["data"]["run"]["steps"][1]["result"]["returned"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(data_path.contains("nvim-mcp-dbg-"), "{data_path}");
    assert!(
        std::path::Path::new(&data_path)
            .join("lazy/fake-a")
            .is_dir()
    );
    // The seed source is untouched.
    assert!(!std::path::Path::new(&seed).join("fake-a").exists());

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_sandbox_inventory_matches_available_directories() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    // Config-only lock declaration: no plugin directory exists.
    let config_only = token_dir("config-lock");
    std::fs::write(config_only.path().join("init.lua"), "vim.g.cfg = 1")?;
    std::fs::write(
        config_only.path().join("lazy-lock.json"),
        r#"{"ghost-plugin": {"commit": "0"}}"#,
    )?;
    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "user_config",
            "config_path": config_only.path()
        }),
    )
    .await?;
    let planned = &plan["data"]["plan"];
    assert_eq!(planned["plugins"]["detected"], json!(0));
    assert_eq!(planned["plugins"]["missing"], json!(["ghost-plugin"]));
    assert_eq!(planned["requires_confirmation"], json!(true));

    // Data-only lock directory: zero actual plugins, the lock-only directory
    // is not mounted as a plugin, and the missing name is reported once.
    let data_only = token_dir("data-lock");
    std::fs::write(
        data_only.path().join("lazy-lock.json"),
        r#"{"ghost-plugin": {"commit": "0"}}"#,
    )?;
    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "clean",
            "data_dirs": [data_only.path()]
        }),
    )
    .await?;
    let planned = &plan["data"]["plan"];
    assert_eq!(planned["plugins"]["detected"], json!(0));
    assert_eq!(planned["plugins"]["missing"], json!(["ghost-plugin"]));
    assert_eq!(planned["requires_confirmation"], json!(true));

    let created = create(
        &service,
        json!({
            "mode": "clean",
            "data_dirs": [data_only.path()],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let runtime = run(
        &service,
        &id,
        json!([{ "type": "query", "probe": "runtime" }]),
    )
    .await?;
    let runtime_paths = array(&runtime["data"]["run"]["steps"][0]["result"]["runtimepath"]);
    let canonical_data = data_only.path().canonicalize()?;
    assert!(
        !runtime_paths
            .iter()
            .any(|entry| entry.as_str() == Some(canonical_data.to_string_lossy().as_ref())),
        "lock-only data dir must not be placed on runtimepath: {runtime_paths:?}"
    );
    destroy(&service, &id).await?;

    // Empty lazy container is not a plugin either.
    let empty_lazy = token_dir("empty-lazy");
    std::fs::create_dir_all(empty_lazy.path().join("lazy"))?;
    let config = token_dir("empty-lazy-config");
    std::fs::write(config.path().join("init.lua"), "vim.g.cfg = 1")?;
    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "user_config",
            "config_path": config.path(),
            "data_dirs": [empty_lazy.path()]
        }),
    )
    .await?;
    assert_eq!(plan["data"]["plan"]["plugins"]["detected"], json!(0));

    // Cross-source fill: a lock in the config is satisfied by seed plugins,
    // and a direct plugin data directory counts as one installed plugin.
    let seed = token_dir("cross-seed");
    std::fs::create_dir_all(seed.path().join("lazy").join("cross-plugin"))?;
    std::fs::write(
        config.path().join("lazy-lock.json"),
        r#"{"cross-plugin": {}}"#,
    )?;
    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "user_config",
            "config_path": config.path(),
            "seed_data_from": seed.path()
        }),
    )
    .await?;
    assert_eq!(plan["data"]["plan"]["plugins"]["detected"], json!(1));
    assert_eq!(plan["data"]["plan"]["plugins"]["missing"], json!([]));

    let direct = token_dir("direct");
    let direct_plugin = direct.path().join("direct-plugin");
    std::fs::create_dir_all(&direct_plugin)?;
    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "clean",
            "data_dirs": [direct_plugin]
        }),
    )
    .await?;
    assert_eq!(plan["data"]["plan"]["plugins"]["detected"], json!(1));

    // A malformed lock file reports its source in warnings and risks.
    let broken = token_dir("broken-lock");
    std::fs::write(broken.path().join("init.lua"), "vim.g.cfg = 1")?;
    std::fs::write(broken.path().join("lazy-lock.json"), "{ not json")?;
    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "user_config",
            "config_path": broken.path()
        }),
    )
    .await?;
    let warnings = array(&plan["data"]["plan"]["plugins"]["warnings"]);
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains("lazy-lock.json"), "{warning}");
    assert!(warning.contains("invalid lock file"), "{warning}");
    assert!(
        array(&plan["data"]["plan"]["risks"])
            .iter()
            .any(|risk| risk.as_str().unwrap().contains("invalid lock file")),
        "{plan}"
    );

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_sandbox_startup_errors_are_visible_and_still_clean_up() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    let bad = token_dir("bad-init");
    std::fs::write(bad.path().join("init.lua"), r#"error("startup boom")"#)?;
    let created = create(
        &service,
        json!({ "mode": "user_config", "config_path": bad.path(), "confirm_trusted": true }),
    )
    .await?;
    assert_eq!(
        created["data"]["status"],
        json!("ready"),
        "ready only means the RPC channel is reachable"
    );
    let bad_id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let bad_pid = created["data"]["pid"].as_u64().unwrap() as u32;
    let bad_root = created["data"]["private_root"]
        .as_str()
        .unwrap()
        .to_string();

    let messages = run(
        &service,
        &bad_id,
        json!([{ "type": "query", "probe": "messages" }]),
    )
    .await?;
    let lines = array(&messages["data"]["run"]["steps"][0]["result"]["lines"]);
    assert!(
        lines
            .iter()
            .any(|line| line.as_str().unwrap_or_default().contains("startup boom")),
        "startup error evidence must be visible: {lines:?}"
    );
    let errmsg = run(
        &service,
        &bad_id,
        json!([{ "type": "lua", "code": "return vim.v.errmsg" }]),
    )
    .await?;
    assert_eq!(step_status(&errmsg["data"]["run"], 0), "ok");

    let cleaned = destroy(&service, &bad_id).await?;
    assert_eq!(cleaned["data"]["cleanup"]["process_reaped"], json!(true));
    assert_eq!(cleaned["data"]["cleanup"]["directory_removed"], json!(true));
    assert!(!process_exists(bad_pid)?);
    assert!(!std::path::Path::new(&bad_root).exists());

    let good = token_dir("good-init");
    std::fs::write(good.path().join("init.lua"), "vim.g.good_init = 42")?;
    let created = create(
        &service,
        json!({ "mode": "user_config", "config_path": good.path(), "confirm_trusted": true }),
    )
    .await?;
    let good_id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let behavior = run(
        &service,
        &good_id,
        json!([
            { "type": "lua", "code": "return vim.g.good_init" },
            { "type": "query", "probe": "messages" }
        ]),
    )
    .await?;
    assert_eq!(
        behavior["data"]["run"]["steps"][0]["result"]["returned"],
        json!(42)
    );
    let good_lines = array(&behavior["data"]["run"]["steps"][1]["result"]["lines"]);
    assert!(
        !good_lines
            .iter()
            .any(|line| line.as_str().unwrap_or_default().contains("startup boom")),
        "{good_lines:?}"
    );
    let cleaned = destroy(&service, &good_id).await?;
    assert_eq!(cleaned["data"]["cleanup"]["process_reaped"], json!(true));
    assert_eq!(cleaned["data"]["cleanup"]["directory_removed"], json!(true));

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_sandbox_without_data_dir_warns_about_missing_plugins() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "user_config",
            "config_path": fixture("debug/config")
        }),
    )
    .await?;
    let risks = array(&plan["data"]["plan"]["risks"]);
    assert!(
        risks.iter().any(|risk| {
            risk.as_str()
                .unwrap()
                .contains("No host data directory was provided")
        }),
        "{risks:?}"
    );
    assert_eq!(plan["data"]["plan"]["plugins"]["detected"], json!(0));
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_sandbox_offline_blocks_git_clone_with_evidence() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let config = token_dir("offline-git");
    std::fs::write(
        config.path().join("init.lua"),
        r#"
local target = vim.fn.stdpath("data") .. "/cloned"
local output = vim.fn.system({ "git", "clone", "https://example.invalid/repo.git", target })
io.stderr:write(output .. "\n")
vim.cmd("cquit 1")
"#,
    )?;
    let failed = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": config.path(),
            "confirm_trusted": true,
            "startup_timeout_ms": 8000
        }),
    )
    .await
    .unwrap_err();
    let data = failed.data.expect("structured error");
    assert_eq!(data["error_type"], json!("sandbox_start_failed"));
    assert_eq!(data["cleanup"]["process_reaped"], json!(true));
    assert_eq!(data["cleanup"]["directory_removed"], json!(true));
    let message = failed.message;
    assert!(
        message.contains("Network is disabled") && message.contains("allow_network=false"),
        "{message}"
    );
    assert!(
        message.to_lowercase().contains("git clone")
            || message.to_lowercase().contains("failed to connect")
            || message.to_lowercase().contains("proxy"),
        "{message}"
    );
    assert!(data["log_tail"].as_str().is_some());
    assert_eq!(data["residual_pid"], Value::Null);
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_sandbox_startup_timeout_reports_structured_failure() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let hang = token_dir("timeout-structured");
    std::fs::write(hang.path().join("init.lua"), BUSY_INIT)?;
    let started = std::time::Instant::now();
    let failed = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": hang.path(),
            "confirm_trusted": true,
            "startup_timeout_ms": 700
        }),
    )
    .await
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "timeout budget was not honored"
    );
    let data = failed.data.expect("structured error");
    assert_eq!(data["error_type"], json!("sandbox_start_failed"));
    assert_eq!(data["stage"], json!("handshake"));
    assert!(data["pid"].as_u64().unwrap() > 0);
    assert_eq!(data["residual_pid"], Value::Null);
    assert_eq!(data["cleanup"]["process_reaped"], json!(true));
    assert_eq!(data["cleanup"]["directory_removed"], json!(true));
    assert!(data.as_object().unwrap().contains_key("log_tail"), "{data}");
    assert!(
        failed.message.to_lowercase().contains("timeout")
            || failed.message.contains("did not complete"),
        "{}",
        failed.message
    );
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_sandbox_ttl_list_remaining_renew_and_expire() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "minimal",
            "ttl_ms": 800
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid = created["data"]["pid"].as_u64().unwrap() as u32;
    let root = created["data"]["private_root"]
        .as_str()
        .unwrap()
        .to_string();

    let first_list = list_experiments(&service).await?;
    let first = find(&first_list, |e| e["experiment_id"] == json!(id));
    let remaining_before = first["remaining_ms"].as_u64().unwrap();
    assert!(remaining_before > 0, "{first}");
    assert_eq!(first["status"], json!("ready"));

    tokio::time::sleep(Duration::from_millis(300)).await;
    let before_run_list = list_experiments(&service).await?;
    let before_run = find(&before_run_list, |e| e["experiment_id"] == json!(id));
    let remaining_before_run = before_run["remaining_ms"].as_u64().unwrap();
    assert!(
        remaining_before_run < remaining_before,
        "idle time should reduce the remaining lifetime"
    );
    let renewed = run(
        &service,
        &id,
        json!([{ "type": "lua", "code": "return 1" }]),
    )
    .await?;
    assert_eq!(step_status(&renewed["data"]["run"], 0), "ok");
    let second_list = list_experiments(&service).await?;
    let second = find(&second_list, |e| e["experiment_id"] == json!(id));
    let remaining_after = second["remaining_ms"].as_u64().unwrap();
    assert!(
        remaining_after > remaining_before_run,
        "touch should renew the sandbox: before_run={remaining_before_run} after={remaining_after}"
    );

    // Let the sandbox idle past its TTL; the next list triggers reaping.
    tokio::time::sleep(Duration::from_millis(950)).await;
    let expired_list = list_experiments(&service).await?;
    let expired = find(&expired_list, |e| e["experiment_id"] == json!(id));
    assert_eq!(expired["status"], json!("expired"), "{expired}");
    assert_eq!(expired["expired"], json!(true));
    assert_eq!(expired["reclaimed"], json!(true));
    assert_eq!(expired["remaining_ms"], json!(0));
    assert!(!process_exists(pid)?, "expired child must be reaped");
    assert!(
        !std::path::Path::new(&root).exists(),
        "expired private directory must be removed"
    );
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U2: plugin loading and controlled reload
// =============================================================================

fn copy_fixture_plugin(
    source: &str,
    token: &str,
) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let keep = std::env::temp_dir().join(format!("nvim-mcp-dbg-test-{token}-plugin"));
    if keep.exists() {
        std::fs::remove_dir_all(&keep)?;
    }
    let src = std::path::PathBuf::from(fixture(source));
    copy_tree(&src, &keep, &src)?;
    Ok(keep)
}

#[tokio::test]
#[traced_test]
async fn test_custom_without_config_path_loads_only_declared_plugin() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/plugin-dev")],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        created["data"]["plan"]["entry"],
        json!("generated minimal custom entry")
    );
    let answer = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "return vim.g.nvim_mcp_generated_custom_init" },
            { "type": "lua", "code": "return vim.g.plugin_dev_plugin_loaded" },
            { "type": "lua", "code": "return vim.g.plugin_dev_after_loaded" },
            { "type": "query", "probe": "environment" }
        ]),
    )
    .await?;
    let report = &answer["data"]["run"];
    assert_eq!(step_status(report, 0), "ok");
    assert_eq!(report["steps"][0]["result"]["returned"], json!(true));
    assert_eq!(report["steps"][1]["result"]["returned"], json!(1));
    let entry = report["steps"][3]["result"]["config"]["entry"]
        .as_str()
        .unwrap();
    assert!(entry.ends_with("custom/init.lua"), "{entry}");
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_link_vs_copy_reload_reads_changed_plugin() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let link_plugin = copy_fixture_plugin("debug/plugins/plugin-dev", "link")?;
    let copy_plugin = copy_fixture_plugin("debug/plugins/plugin-dev", "copy")?;

    // Link mode: edits are visible immediately after reload.
    let linked = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [link_plugin],
            "plugin_source": "link",
            "confirm_trusted": true
        }),
    )
    .await?;
    assert_eq!(linked["data"]["isolation_not_guaranteed"], json!(true));
    assert_eq!(
        linked["data"]["plan"]["isolation_not_guaranteed"],
        json!(true)
    );
    assert!(
        linked["data"]["plan"]["risks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("隔离不成立"))
    );
    let link_id = linked["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let first = run(
        &service,
        &link_id,
        json!([{ "type": "lua", "code": "return require('plugin_dev').version" }]),
    )
    .await?;
    assert_eq!(
        first["data"]["run"]["steps"][0]["result"]["returned"],
        json!("v1")
    );
    let lua_file = link_plugin.join("lua/plugin_dev/init.lua");
    let original = std::fs::read_to_string(&lua_file)?;
    std::fs::write(&lua_file, original.replace("\"v1\"", "\"v2\""))?;
    let changed = run(
        &service,
        &link_id,
        json!([
            { "type": "reload" },
            { "type": "lua", "code": "return require('plugin_dev').version" }
        ]),
    )
    .await?;
    assert_eq!(step_status(&changed["data"]["run"], 0), "ok", "{changed}");
    assert_eq!(
        changed["data"]["run"]["steps"][1]["result"]["returned"],
        json!("v2")
    );
    destroy(&service, &link_id).await?;

    // Copy mode: same edits stay invisible after reload, and the plan says why.
    let copied = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [copy_plugin],
            "confirm_trusted": true
        }),
    )
    .await?;
    assert_eq!(copied["data"]["isolation_not_guaranteed"], json!(false));
    let copy_id = copied["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let before = run(
        &service,
        &copy_id,
        json!([{ "type": "lua", "code": "return require('plugin_dev').version" }]),
    )
    .await?;
    assert_eq!(
        before["data"]["run"]["steps"][0]["result"]["returned"],
        json!("v1")
    );
    let copy_lua = copy_plugin.join("lua/plugin_dev/init.lua");
    let original = std::fs::read_to_string(&copy_lua)?;
    std::fs::write(&copy_lua, original.replace("\"v1\"", "\"v2\""))?;
    let same = run(
        &service,
        &copy_id,
        json!([
            { "type": "reload" },
            { "type": "lua", "code": "return require('plugin_dev').version" }
        ]),
    )
    .await?;
    assert_eq!(step_status(&same["data"]["run"], 0), "ok", "{same}");
    assert_eq!(
        same["data"]["run"]["steps"][1]["result"]["returned"],
        json!("v1")
    );
    destroy(&service, &copy_id).await?;

    let _ = std::fs::remove_dir_all(&link_plugin);
    let _ = std::fs::remove_dir_all(&copy_plugin);
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_reload_reports_errors_clears_modules_and_replays_setup() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let plugin = copy_fixture_plugin("debug/plugins/plugin-dev", "reload-errors")?;
    std::fs::write(
        plugin.join("plugin").join("zz_bad.lua"),
        "this is not lua (",
    )?;

    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [plugin],
            "plugin_source": "link",
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Load the module and set an unrelated cache entry, then reload with a
    // prefix and an explicit setup call.
    let loaded = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "require('plugin_dev'); package.loaded['keepme'] = {}; return true" }
        ]),
    )
    .await?;
    assert_eq!(step_status(&loaded["data"]["run"], 0), "ok", "{loaded}");

    let reloaded = run(
        &service,
        &id,
        json!([
            {
                "type": "reload",
                "module_prefixes": ["plugin_dev", "no.such.prefix"]
            },
            { "type": "lua", "code": "return package.loaded['plugin_dev'] == nil" },
            { "type": "lua", "code": "return package.loaded['keepme'] ~= nil" },
            {
                "type": "reload",
                "setup": { "module": "plugin_dev", "config": { "value": "custom" } }
            },
            { "type": "lua", "code": "return vim.g.plugin_dev_setup_count" },
            { "type": "lua", "code": "return vim.g.plugin_dev_setup_value" }
        ]),
    )
    .await?;
    let report = &reloaded["data"]["run"];
    assert_eq!(step_status(report, 0), "ok", "{reloaded}");
    let reload_result = &report["steps"][0]["result"];
    assert!(
        !array(&reload_result["errors"]).is_empty(),
        "syntax error must be reported: {reload_result}"
    );
    assert!(
        array(&reload_result["reloaded"])
            .iter()
            .any(|entry| entry["type"] == json!("script")
                && entry["name"].as_str().unwrap().ends_with("plugin_dev.lua")),
        "{reload_result}"
    );
    assert!(
        array(&reload_result["reloaded"])
            .iter()
            .any(|entry| entry["type"] == json!("script")
                && entry["name"]
                    .as_str()
                    .unwrap()
                    .ends_with("plugin_dev_after.lua")),
        "{reload_result}"
    );
    assert!(
        array(&reload_result["reloaded"])
            .iter()
            .any(|entry| entry["type"] == json!("module") && entry["name"] == json!("plugin_dev")),
        "{reload_result}"
    );
    assert!(
        array(&reload_result["skipped"])
            .iter()
            .any(|entry| entry["type"] == json!("module_prefix")
                && entry["name"] == json!("no.such.prefix")),
        "{reload_result}"
    );
    // The syntax error does not stop the rest of the reload.
    assert_eq!(
        report["steps"][1]["result"]["returned"],
        json!(true),
        "{reloaded}"
    );
    assert_eq!(report["steps"][2]["result"]["returned"], json!(true));
    assert_eq!(step_status(report, 3), "ok", "{reloaded}");
    assert_eq!(report["steps"][4]["result"]["returned"], json!(1));
    assert_eq!(report["steps"][5]["result"]["returned"], json!("custom"));

    // Reload without explicit setup skips it rather than replaying blindly.
    let skipped_setup = call(
        &service,
        "debug_sandbox",
        json!({ "action": "reload", "experiment_id": id }),
    )
    .await?;
    assert!(
        array(&skipped_setup["data"]["skipped"])
            .iter()
            .any(|entry| entry["type"] == json!("setup")),
        "{skipped_setup}"
    );
    destroy(&service, &id).await?;
    let _ = std::fs::remove_dir_all(&plugin);
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_reload_distinguishes_script_execution_from_setup_effect() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let plugin_root = token_dir("reload-guard-plugin");
    let plugin = plugin_root.path().join("guard-plugin");
    std::fs::create_dir_all(plugin.join("lua").join("guard_plugin"))?;
    std::fs::create_dir_all(plugin.join("plugin"))?;
    let module = plugin.join("lua").join("guard_plugin").join("init.lua");
    let module_v1 = r#"local M = {}
M.version = "v1"
function M.setup(opts)
    vim.g.guard_setup_count = (vim.g.guard_setup_count or 0) + 1
    vim.g.guard_setup_value = opts and opts.value or "none"
    return M
end
return M
"#;
    std::fs::write(&module, module_v1)?;
    std::fs::write(
        plugin.join("plugin").join("guard.lua"),
        r#"if vim.g.guard_plugin_loaded then return end
vim.g.guard_plugin_loaded = true
require("guard_plugin").setup({ value = "initial" })
"#,
    )?;
    let config = token_dir("reload-guard-config");
    std::fs::write(
        config.path().join("init.lua"),
        r#"vim.g.unrelated_user_global = "keep""#,
    )?;

    let created = create(
        &service,
        json!({
            "mode": "custom",
            "config_path": config.path().join("init.lua"),
            "plugin_dirs": [plugin],
            "plugin_source": "link",
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let query_state = |id: String| {
        let service = &service;
        async move {
            let result = run(
                service,
                &id,
                json!([
                    { "type": "lua", "code": "return vim.g.guard_plugin_loaded" },
                    { "type": "lua", "code": "return vim.g.guard_setup_count" },
                    { "type": "lua", "code": "return vim.g.guard_setup_value" },
                    { "type": "lua", "code": "return vim.g.unrelated_user_global" }
                ]),
            )
            .await?;
            Ok::<Value, ToolError>(json!({
                "loaded": result["data"]["run"]["steps"][0]["result"]["returned"],
                "count": result["data"]["run"]["steps"][1]["result"]["returned"],
                "value": result["data"]["run"]["steps"][2]["result"]["returned"],
                "unrelated": result["data"]["run"]["steps"][3]["result"]["returned"],
            }))
        }
    };

    let initial = query_state(id.clone()).await?;
    assert_eq!(
        initial,
        json!({
            "loaded": true,
            "count": 1,
            "value": "initial",
            "unrelated": "keep"
        })
    );

    // Edit the linked module; the guarded plugin script runs again but the
    // guard prevents setup from taking effect.
    std::fs::write(&module, module_v1.replace("\"v1\"", "\"v2\""))?;
    let reloaded = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "reload",
            "experiment_id": id,
            "module_prefixes": ["guard_plugin"]
        }),
    )
    .await?;
    let data = &reloaded["data"];
    assert_eq!(data["setup_applied"], json!(false), "{reloaded}");
    assert!(
        array(&data["scripts_executed"]).iter().any(|name| name
            .as_str()
            .unwrap_or_default()
            .ends_with("plugin/guard.lua")),
        "{reloaded}"
    );
    assert!(
        array(&data["warnings"]).iter().any(|warning| {
            warning
                .as_str()
                .unwrap_or_default()
                .contains("global load guards")
        }),
        "{reloaded}"
    );
    assert!(
        array(&reloaded["warnings"]).iter().any(|warning| warning
            .as_str()
            .unwrap_or_default()
            .contains("Do not bulk-delete")),
        "{reloaded}"
    );
    let after_script_reload = query_state(id.clone()).await?;
    assert_eq!(
        after_script_reload,
        json!({
            "loaded": true,
            "count": 1,
            "value": "initial",
            "unrelated": "keep"
        }),
        "script execution alone must not claim setup took effect"
    );
    let version = run(
        &service,
        &id,
        json!([{ "type": "lua", "code": "return require('guard_plugin').version" }]),
    )
    .await?;
    assert_eq!(
        version["data"]["run"]["steps"][0]["result"]["returned"],
        json!("v2")
    );

    // Explicit setup applies on top of the still-set guard without touching
    // unrelated user globals.
    let setup_reloaded = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "reload",
            "experiment_id": id,
            "module_prefixes": ["guard_plugin"],
            "setup": { "module": "guard_plugin", "config": { "value": "explicit" } }
        }),
    )
    .await?;
    assert_eq!(
        setup_reloaded["data"]["setup_applied"],
        json!(true),
        "{setup_reloaded}"
    );
    let after_setup = query_state(id.clone()).await?;
    assert_eq!(
        after_setup,
        json!({
            "loaded": true,
            "count": 2,
            "value": "explicit",
            "unrelated": "keep"
        })
    );

    // Rebuilding the instance starts with fresh globals; unrelated user
    // globals are still preserved by the configuration, not deleted by reload.
    let rebuilt = create(
        &service,
        json!({
            "mode": "custom",
            "config_path": config.path().join("init.lua"),
            "plugin_dirs": [plugin],
            "plugin_source": "link",
            "confirm_trusted": true
        }),
    )
    .await?;
    let rebuilt_id = rebuilt["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let rebuilt_state = query_state(rebuilt_id.clone()).await?;
    assert_eq!(
        rebuilt_state,
        json!({
            "loaded": true,
            "count": 1,
            "value": "initial",
            "unrelated": "keep"
        })
    );

    destroy(&service, &rebuilt_id).await?;
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U3: test runner and output budget
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_run_tests_plenary_mini_and_step_tests() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                fixture("debug/plugins/mini-test-upstream"),
                fixture("debug/plugins/test-fixture")
            ],
            "files": [
                fixture("debug/tests/plenary_basic_spec.lua"),
                fixture("debug/tests/test_real_mini.lua")
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let plenary = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "plenary_basic_spec.lua" }),
    )
    .await?;
    let data = &plenary["data"];
    assert_eq!(data["runner"], json!("plenary"), "{plenary}");
    assert_eq!(data["counts"]["pass"], json!(1), "{plenary}");
    assert_eq!(data["counts"]["fail"], json!(1));
    assert_eq!(data["counts"]["error"], json!(0));
    assert_eq!(data["status"], json!("failed"));
    assert_eq!(data["parsed"], json!(true));
    let failures = array(&data["failures"]);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["name"], json!("fails one"));
    assert!(
        failures[0]["output"]
            .as_str()
            .unwrap()
            .contains("eq did not hold"),
        "{failures:?}"
    );
    let report_path = data["report_path"].as_str().expect("report path");
    assert!(std::path::Path::new(report_path).is_file());
    assert_eq!(data["failure_names"], json!(["fails one"]));

    let mini = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "test_real_mini.lua" }),
    )
    .await?;
    assert_eq!(mini["data"]["runner"], json!("mini"), "{mini}");
    assert_eq!(mini["data"]["counts"]["pass"], json!(2), "{mini}");
    assert_eq!(mini["data"]["counts"]["fail"], json!(1), "{mini}");
    assert_eq!(mini["data"]["status"], json!("failed"), "{mini}");
    let failures = array(&mini["data"]["failures"]);
    assert_eq!(
        failures[0]["name"],
        json!("test_real_mini.lua | fails"),
        "{mini}"
    );
    let output = failures[0]["output"].as_str().unwrap();
    assert!(
        output.contains("Left:  1") && output.contains("Right: 2"),
        "{output}"
    );

    // The same runner is available as a step inside a step sequence.
    let stepped = run(
        &service,
        &id,
        json!([
            { "type": "tests", "runner": "plenary", "file": "plenary_basic_spec.lua" }
        ]),
    )
    .await?;
    let report = &stepped["data"]["run"];
    assert_eq!(step_status(report, 0), "failed", "{stepped}");
    assert_eq!(report["steps"][0]["result"]["counts"]["fail"], json!(1));
    assert_eq!(
        report["steps"][0]["result"]["failure_names"],
        json!(["fails one"])
    );
    assert!(report["steps"][0]["result"]["page"].is_object());
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_run_tests_lua_runner_conflict_missing_runner_and_env() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let scripts = token_dir("lua-tests");
    let large = scripts.path().join("large_output.lua");
    std::fs::write(
        &large,
        r#"
local big = string.rep("x", 40000)
print(vim.json.encode({
    pass = 1,
    fail = 2,
    failures = {
        { name = "large failure one", output = big },
        { name = "large failure two", output = big },
    },
}))
"#,
    )?;
    let conflict = scripts.path().join("exit_conflict.lua");
    std::fs::write(
        &conflict,
        r#"
print(vim.json.encode({ pass = 1, fail = 0 }))
vim.cmd("cquit 3")
"#,
    )?;
    let env_script = scripts.path().join("env_check.lua");
    std::fs::write(
        &env_script,
        r#"
local config = vim.fn.stdpath("config")
local rtp = vim.o.runtimepath
local plugin_ok = #vim.api.nvim_get_runtime_file("lua/plenary/busted.lua", false) > 0
local ok = config:find("nvim-mcp-dbg-", 1, true) ~= nil
    and rtp:find("nvim-mcp-dbg-", 1, true) ~= nil
    and plugin_ok
if ok then
    print(vim.json.encode({ pass = 1, fail = 0 }))
else
    print(vim.json.encode({
        pass = 0,
        fail = 1,
        failures = { { name = "sandbox env", output = "config=" .. config .. " rtp=" .. rtp } },
    }))
end
"#,
    )?;

    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/test-fixture")],
            "files": [large, conflict, env_script, fixture("debug/tests/plenary_timeout_spec.lua")],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Large output: names stay on the first page, full report is on disk.
    let first = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "lua",
            "file": "large_output.lua",
            "limit": 1
        }),
    )
    .await?;
    assert_eq!(first["data"]["counts"]["fail"], json!(2));
    assert_eq!(first["page"]["returned"], json!(1));
    assert_eq!(first["page"]["total"], json!(2));
    assert_eq!(first["page"]["next_cursor"], json!(1));
    assert_eq!(
        array(&first["data"]["failures"])[0]["name"],
        json!("large failure one")
    );
    assert!(serde_json::to_string(&first)?.len() <= 64 * 1024);
    let second = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "lua",
            "file": "large_output.lua",
            "cursor": 1,
            "limit": 1
        }),
    )
    .await?;
    assert_eq!(
        array(&second["data"]["failures"])[0]["name"],
        json!("large failure two")
    );
    assert_eq!(second["page"]["next_cursor"], Value::Null);
    let report_path = first["data"]["report_path"].as_str().unwrap();
    let saved = std::fs::read_to_string(report_path)?;
    assert!(saved.len() > 64 * 1024, "full report should exceed 64 KiB");
    assert!(saved.contains("large failure two"));

    // Non-zero exit with parseable output: parsed result prevails with the
    // exit code recorded; the conflict is conservatively marked failed.
    let conflict_answer = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "runner": "lua", "file": "exit_conflict.lua" }),
    )
    .await?;
    assert_eq!(conflict_answer["data"]["exit_code"], json!(3));
    assert_eq!(conflict_answer["data"]["parsed"], json!(true));
    assert_eq!(conflict_answer["data"]["counts"]["error"], json!(1));
    assert!(
        array(&conflict_answer["data"]["failures"])
            .iter()
            .any(|f| f["name"] == json!("process_exit"))
    );
    assert_eq!(conflict_answer["data"]["status"], json!("failed"));

    // Timeout keeps completed cases and the report path.
    let timed_out = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "plenary",
            "file": "plenary_timeout_spec.lua",
            "timeout_ms": 400
        }),
    )
    .await?;
    assert_eq!(timed_out["data"]["timed_out"], json!(true));
    assert_eq!(timed_out["data"]["status"], json!("timeout"));
    assert!(
        timed_out["data"]["counts"]["pass"].as_u64().unwrap() >= 1,
        "completed cases must be kept: {timed_out}"
    );
    assert!(timed_out["data"]["report_path"].as_str().is_some());

    // The test subprocess uses the sandbox XDG environment and runtimepath.
    let env_answer = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "runner": "lua", "file": "env_check.lua" }),
    )
    .await?;
    assert_eq!(
        env_answer["data"]["counts"]["pass"],
        json!(1),
        "{env_answer}"
    );
    assert_eq!(env_answer["data"]["counts"]["fail"], json!(0));

    destroy(&service, &id).await?;

    // A runner that is not installed is reported as runner_missing, never as
    // zero passing tests.
    let minimal = create(
        &service,
        json!({
            "mode": "minimal",
            "files": [env_script]
        }),
    )
    .await?;
    let minimal_id = minimal["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let missing = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": minimal_id, "runner": "plenary", "file": "env_check.lua" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        missing.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("runner_missing")),
        "{missing}"
    );
    assert!(missing.message.contains("runner_missing"));

    // M18: mini.test missing in the sandbox is runner_missing.
    let missing_mini = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": minimal_id, "runner": "mini", "file": "env_check.lua" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        missing_mini.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("runner_missing")),
        "{missing_mini}"
    );
    destroy(&service, &minimal_id).await?;

    // M19: the simplified stand-in is rejected on the real mini path.
    let stub_experiment = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/test-fixture")],
            "files": [fixture("debug/tests/mini_basic_spec.lua")],
            "confirm_trusted": true
        }),
    )
    .await?;
    let stub_id = stub_experiment["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let stub = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": stub_id, "runner": "mini", "file": "mini_basic_spec.lua" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        stub.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("runner_invalid")),
        "{stub}"
    );
    assert!(
        stub.message.contains("source verification failed"),
        "{stub}"
    );
    destroy(&service, &stub_id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U4: input simulation and observability
// =============================================================================

async fn interactive_experiment(
    service: &Mcp,
    _token: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let created = create(
        service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/interactive")],
            "plugin_source": "link",
            "confirm_trusted": true
        }),
    )
    .await?;
    assert_eq!(created["data"]["status"], json!("ready"), "{created}");
    Ok(created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string())
}

#[tokio::test]
#[traced_test]
async fn test_keys_open_float_and_assertions_report_actual_values() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let id = interactive_experiment(&service, "interactive-float").await?;

    let passed = run(
        &service,
        &id,
        json!([
            { "type": "keys", "keys": "<CR>" },
            { "type": "assert", "query": { "probe": "window" }, "path": "relative", "op": "eq", "value": "editor" },
            { "type": "assert", "query": { "probe": "window" }, "path": "anchor", "op": "eq", "value": "NW" },
            { "type": "assert", "query": { "probe": "window" }, "path": "first_line", "op": "eq", "value": "hello float" }
        ]),
    )
    .await?;
    let report = &passed["data"]["run"];
    assert_eq!(report["completed"], json!(true), "{passed}");
    assert_eq!(report["steps"][0]["result"]["mode"], json!("input"));
    assert_eq!(report["steps"][0]["result"]["sent"], json!("<CR>"));

    // A mismatch reports the actual value, not only a generic failure.
    let mismatched = run(
        &service,
        &id,
        json!([
            { "type": "keys", "keys": "<CR>" },
            { "type": "assert", "query": { "probe": "window" }, "path": "first_line", "op": "eq", "value": "expected other text" }
        ]),
    )
    .await?;
    let report = &mismatched["data"]["run"];
    assert_eq!(step_status(report, 1), "failed");
    assert_eq!(report["steps"][1]["result"]["actual"], json!("hello float"));
    assert!(
        report["steps"][1]["message"]
            .as_str()
            .unwrap()
            .contains("hello float")
    );
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_keys_insert_normal_and_invalid_key_sequence() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let id = interactive_experiment(&service, "interactive-keys").await?;

    let result = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {''}); return true" },
            { "type": "keys", "mode": "insert", "keys": "hello" },
            { "type": "assert", "lua": "vim.api.nvim_get_current_line()", "op": "eq", "value": "hello" },
            { "type": "assert", "lua": "vim.api.nvim_win_get_cursor(0)[2]", "op": "eq", "value": 4 },
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {''}); return true" },
            { "type": "keys", "mode": "normal", "keys": "ihello<Esc>" },
            { "type": "assert", "lua": "vim.api.nvim_get_current_line()", "op": "eq", "value": "hello" },
            { "type": "assert", "lua": "vim.api.nvim_win_get_cursor(0)[2]", "op": "eq", "value": 4 }
        ]),
    )
    .await?;
    assert_eq!(result["data"]["run"]["completed"], json!(true), "{result}");
    assert_eq!(
        result["data"]["run"]["steps"][1]["result"]["sent"],
        json!("ihello<Esc>")
    );
    assert_eq!(
        result["data"]["run"]["steps"][5]["result"]["sent"],
        json!("ihello<Esc>")
    );

    let invalid = run(
        &service,
        &id,
        json!([
            { "type": "keys", "keys": "<Nope>" },
            { "type": "lua", "code": "vim.g.after_invalid = true; return true" }
        ]),
    )
    .await?;
    let report = &invalid["data"]["run"];
    assert_eq!(report["completed"], json!(false));
    assert_eq!(report["failed_index"], json!(0));
    assert_eq!(step_status(report, 0), "error");
    assert_eq!(report["steps"].as_array().unwrap().len(), 1);
    let message = report["steps"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("<Nope>") && message.contains("<Nope>"),
        "{message}"
    );
    let check = run(
        &service,
        &id,
        json!([{ "type": "lua", "code": "return vim.g.after_invalid == nil" }]),
    )
    .await?;
    assert_eq!(
        check["data"]["run"]["steps"][0]["result"]["returned"],
        json!(true)
    );
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_complete_extmarks_statusline_and_screen_probes() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let id = interactive_experiment(&service, "interactive-observe").await?;

    let complete = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'pr'}); vim.opt.completeopt = {'menuone', 'menu', 'noselect'}; return true" },
            { "type": "keys", "keys": "i" },
            { "type": "lua", "code": "vim.fn.complete(2, {'print', 'printf'}); return true" },
            { "type": "assert", "query": { "probe": "complete" }, "path": "item_count", "op": "eq", "value": 2 },
            { "type": "assert", "query": { "probe": "complete" }, "path": "items.0.word", "op": "eq", "value": "print" },
            { "type": "assert", "query": { "probe": "complete" }, "path": "pum_visible", "op": "truthy" },
            { "type": "assert", "query": { "probe": "complete" }, "path": "mode_contains_ic", "op": "truthy" },
            { "type": "keys", "keys": "<Esc>" },
            { "type": "assert", "query": { "probe": "complete" }, "path": "mode_contains_ic", "op": "falsy" }
        ]),
    )
    .await?;
    assert_eq!(
        complete["data"]["run"]["completed"],
        json!(true),
        "{complete}"
    );

    let extmarks = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "require('interactive').add_virtual_text('virt-test', 15); return true" },
            { "type": "assert", "query": { "probe": "extmarks" }, "path": "extmarks.0.has_virt_text", "op": "truthy" },
            { "type": "assert", "query": { "probe": "extmarks" }, "path": "extmarks.0.virt_text.0.0", "op": "eq", "value": "virt-test" },
            { "type": "assert", "query": { "probe": "extmarks" }, "path": "extmarks.0.priority", "op": "eq", "value": 15 },
            { "type": "lua", "code": "vim.api.nvim_buf_clear_namespace(0, -1, 0, -1); require('interactive').add_plain_mark(); return true" },
            { "type": "assert", "query": { "probe": "extmarks" }, "path": "extmarks.0.has_virt_text", "op": "falsy" }
        ]),
    )
    .await?;
    assert_eq!(
        extmarks["data"]["run"]["completed"],
        json!(true),
        "{extmarks}"
    );

    let statusline = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.g.sl_value = 'READY'; vim.o.statusline = [[%{get(g:, 'sl_value', 'missing')}]]; return true" },
            { "type": "assert", "query": { "probe": "statusline", "params": { "expression": "%{get(g:, 'sl_value', 'missing')}" } }, "path": "str", "op": "eq", "value": "READY" },
            { "type": "assert", "query": { "probe": "statusline" }, "path": "str", "op": "eq", "value": "READY" }
        ]),
    )
    .await?;
    assert_eq!(
        statusline["data"]["run"]["completed"],
        json!(true),
        "{statusline}"
    );

    let screen = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'SCREEN-TEXT', 'second'}); return true" },
            { "type": "screen", "width": 50, "height": 10 }
        ]),
    )
    .await?;
    let report = &screen["data"]["run"];
    assert_eq!(step_status(report, 1), "ok", "{screen}");
    let lines = report["steps"][1]["result"]["lines"]
        .as_array()
        .expect("screen lines");
    assert!(
        lines
            .iter()
            .any(|line| line.as_str().unwrap().contains("SCREEN-TEXT")),
        "{lines:?}"
    );
    assert_eq!(report["steps"][1]["result"]["width"], json!(50));
    assert_eq!(report["steps"][1]["result"]["height"], json!(10));

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_plugin_fix_loop_with_failing_tests_and_repeatability() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let dirs_before = private_dirs()?;
    let spec_dir = token_dir("fix-loop");
    let spec_file = spec_dir.path().join("fixable_spec.lua");
    std::fs::write(
        &spec_file,
        r#"
describe("plugin fix loop", function()
    it("reports the fixed version", function()
        eq(require("plugin_dev").version, "v2")
    end)
end)
"#,
    )?;

    for round in 0..3 {
        let plugin = copy_fixture_plugin("debug/plugins/plugin-dev", &format!("fix-loop-{round}"))?;
        let created = create(
            &service,
            json!({
                "mode": "custom",
                "plugin_dirs": [plugin, fixture("debug/plugins/test-fixture")],
                "plugin_source": "link",
                "files": [spec_file],
                "confirm_trusted": true
            }),
        )
        .await?;
        let id = created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();

        // Failing baseline: structured failure name and output snippet.
        let baseline = call(
            &service,
            "debug_run_tests",
            json!({ "experiment_id": id, "runner": "plenary", "file": "fixable_spec.lua" }),
        )
        .await?;
        assert_eq!(baseline["data"]["counts"]["fail"], json!(1), "{baseline}");
        assert_eq!(
            baseline["data"]["failure_names"],
            json!(["reports the fixed version"])
        );
        assert!(
            baseline["data"]["failures"][0]["output"]
                .as_str()
                .unwrap()
                .contains("v1")
        );

        // Fix the linked source, reload, re-run the same test file.
        let lua_file = plugin.join("lua/plugin_dev/init.lua");
        let original = std::fs::read_to_string(&lua_file)?;
        std::fs::write(&lua_file, original.replace("\"v1\"", "\"v2\""))?;
        let reload_step = run(&service, &id, json!([{ "type": "reload" }])).await?;
        assert_eq!(step_status(&reload_step["data"]["run"], 0), "ok");
        let fixed = call(
            &service,
            "debug_run_tests",
            json!({ "experiment_id": id, "runner": "plenary", "file": "fixable_spec.lua" }),
        )
        .await?;
        assert_eq!(fixed["data"]["counts"]["pass"], json!(1), "{fixed}");
        assert_eq!(fixed["data"]["counts"]["fail"], json!(0));
        assert_eq!(fixed["data"]["status"], json!("passed"));

        destroy(&service, &id).await?;
        let _ = std::fs::remove_dir_all(&plugin);
    }

    // Repeatable runs leave no live experiments, processes or private dirs.
    let listed = list_experiments(&service).await?;
    assert!(listed.is_empty(), "{listed:?}");
    assert!(private_dirs()? <= dirs_before, "private directories leaked");
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// UI automation: persistent frames, waits, diffs and float assertions
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_t020_t021_t097_persistent_ui_attaches_once_and_resizes_on_complete_frame()
-> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let config_dir = token_dir("ui-enter");
    std::fs::write(
        config_dir.path().join("init.lua"),
        r#"
vim.g.ui_enter_count = 0
vim.api.nvim_create_autocmd("UIEnter", {
    callback = function() vim.g.ui_enter_count = vim.g.ui_enter_count + 1 end,
})
"#,
    )?;
    let created = create(
        &service,
        json!({
            "mode": "user_config",
            "config_path": config_dir.path(),
            "ui_backend": "persistent",
            "cols": 80,
            "rows": 24,
            "confirm_trusted": true
        }),
    )
    .await?;
    assert_eq!(created["data"]["status"], json!("ready"), "{created}");
    assert_eq!(created["data"]["ui_backend"], json!("persistent"));
    assert_eq!(
        created["data"]["capabilities"]["supports"]["persistent_screen"],
        json!(true)
    );
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Two runs read the same persistent attachment: UIEnter fires only once.
    let first = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'中文ABC', 'second'}); return true" },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(first["data"]["run"]["completed"], json!(true), "{first}");
    let screen1 = &first["data"]["run"]["steps"][1]["result"];
    assert_eq!(screen1["width"], json!(80));
    assert_eq!(screen1["height"], json!(24));
    assert!(
        screen1["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "中文ABC"),
        "{screen1}"
    );
    let frame1 = screen1["frame_id"].as_str().unwrap().to_string();

    let second = run(
        &service,
        &id,
        json!([
            { "type": "assert", "query": { "probe": "environment" }, "path": "cwd", "op": "truthy" },
            { "type": "lua", "code": "return vim.g.ui_enter_count" },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(second["data"]["run"]["completed"], json!(true), "{second}");
    assert_eq!(
        second["data"]["run"]["steps"][1]["result"]["returned"],
        json!(1)
    );
    let screen2 = &second["data"]["run"]["steps"][2]["result"];
    assert_ne!(screen2["frame_id"], json!(frame1));
    assert!(screen2["seq"].as_u64().unwrap() > screen1["seq"].as_u64().unwrap());

    // Resize from 80x24 to 100x30 waits for a complete frame of the new size.
    let resized = run(
        &service,
        &id,
        json!([
            { "type": "screen", "width": 100, "height": 30 },
            { "type": "screen_diff", "base": frame1 }
        ]),
    )
    .await?;
    assert_eq!(
        resized["data"]["run"]["completed"],
        json!(true),
        "{resized}"
    );
    let screen3 = &resized["data"]["run"]["steps"][0]["result"];
    assert_eq!(screen3["width"], json!(100));
    assert_eq!(screen3["height"], json!(30));
    let diff = &resized["data"]["run"]["steps"][1]["result"];
    assert_eq!(diff["size"]["changed"], json!(true));
    assert_eq!(diff["size"]["before"]["width"], json!(80));
    assert_eq!(diff["size"]["after"]["width"], json!(100));

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_t001_t044_t046_ae1_chinese_float_geometry_and_visibility() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/interactive")],
            "plugin_source": "link",
            "ui_backend": "persistent",
            "cols": 50,
            "rows": 10,
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let run_report = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'中文ABC', ''}); vim.api.nvim_win_set_cursor(0, {1, 0}); return true" },
            { "type": "screen" },
            { "type": "screen_assert", "condition": "text_present", "text": "中文ABC" },
            { "type": "lua", "code": "vim.g.float_win = vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), true, { relative = 'editor', anchor = 'NW', row = 2, col = 4, width = 12, height = 1, border = 'single' }); vim.api.nvim_buf_set_lines(vim.api.nvim_win_get_buf(vim.g.float_win), 0, -1, false, {'浮窗OK'}); return true" },
            { "type": "screen_assert", "float_path": "floats.0", "condition": "text_present", "text": "浮窗OK" },
            { "type": "screen_assert", "float_path": "floats.0", "path": "width", "op": "eq", "value": 12 },
            { "type": "screen_assert", "float_path": "floats.0", "width": 12, "height": 1, "relative": "editor", "anchor": "NW", "row": 2 },
            { "type": "screen_assert", "window": null, "condition": "text_absent", "text": "不存在的文本" },
            { "type": "lua", "code": "vim.api.nvim_win_close(vim.g.float_win, true); return true" },
            { "type": "screen_assert", "path": "count", "op": "eq", "value": 0 }
        ]),
    )
    .await?;
    assert_eq!(
        run_report["data"]["run"]["completed"],
        json!(true),
        "{run_report}"
    );
    let screen = &run_report["data"]["run"]["steps"][1]["result"];
    assert_eq!(screen["width"], json!(50));
    assert_eq!(screen["height"], json!(10));
    assert!(
        screen["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "中文ABC")
    );

    // A wrong coordinate fails with actual/expected evidence and stops later steps.
    let failed = run(
        &service,
        &id,
        json!([
            { "type": "screen", "width": 50, "height": 10 },
            { "type": "screen_assert", "line": 0, "col": 99, "text": "中文ABC" },
            { "type": "lua", "code": "vim.g.should_not_run = true; return true" }
        ]),
    )
    .await?;
    let report = &failed["data"]["run"];
    assert_eq!(report["completed"], json!(false), "{failed}");
    assert_eq!(report["failed_index"], json!(1));
    let failure = &report["steps"][1]["result"];
    assert_eq!(failure["step"], json!(1));
    assert!(
        failure["expected"].is_string() || failure["reason"].is_string(),
        "{failure}"
    );
    assert_eq!(report["steps"].as_array().unwrap().len(), 2);

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// Live UI authorization
// =============================================================================

struct WorkNvim {
    child: std::process::Child,
    socket: String,
    _dir: tempfile::TempDir,
}

impl Drop for WorkNvim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_work_nvim(token: &str) -> Result<WorkNvim, Box<dyn std::error::Error>> {
    let dir = token_dir(token);
    let socket = dir.path().join("work.sock");
    let socket_text = socket.display().to_string();
    let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let rtp = format!("lua vim.opt.rtp:append('{}')", repo.display());
    let child = std::process::Command::new("nvim")
        .args([
            "--headless",
            "-n",
            "-i",
            "NONE",
            "-u",
            "NONE",
            "--listen",
            &socket_text,
            "--cmd",
            &rtp,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let started = std::time::Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            return Err("work nvim did not listen".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(WorkNvim {
        child,
        socket: socket_text,
        _dir: dir,
    })
}

#[tokio::test]
#[traced_test]
async fn test_t035_t037_t038_t040_t042_live_ui_authorization_lifecycle() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let work = start_work_nvim("live-work")?;
    let connected = call(&service, "connect", json!({"target": work.socket})).await?;
    let connection_id = connected["connection_id"].as_str().unwrap().to_string();
    // Local confirmation is answered by a target-side hook, not by caller fields.
    call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "vim.g.nvim_mcp_ui_auto_decision = 'allow'; vim.api.nvim_buf_set_lines(0, 0, -1, false, {'LIVE-BASE'}); return true"
        }),
    )
    .await?;

    // Forged approval fields are ignored: the local prompt still decides.
    let forged = call(
        &service,
        "debug_ui",
        json!({
            "action": "request",
            "connection_id": connection_id,
            "permissions": ["observe"],
            "approved": true,
            "decision": "allow"
        }),
    )
    .await;
    // The local hook allows, but forged fields did not authorize it; the
    // resulting handle still has only the requested observe permission.
    let granted = forged?;
    let observe_handle = granted["data"]["handle_id"].as_str().unwrap().to_string();
    assert_eq!(granted["data"]["permissions"], json!(["observe"]));
    assert_eq!(granted["data"]["status"], json!("granted"));
    assert_eq!(granted["data"]["no_implicit_renewal"], json!(true));

    // Observe-only handle rejects input before sending.
    call(
        &service,
        "debug_ui",
        json!({"action": "attach", "handle_id": observe_handle}),
    )
    .await?;
    let denied_input = call(
        &service,
        "debug_ui",
        json!({"action": "input", "handle_id": observe_handle, "keys": "X"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        denied_input.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("permission_denied")),
        "{denied_input}"
    );
    let observed = call(
        &service,
        "debug_ui",
        json!({"action": "observe", "handle_id": observe_handle}),
    )
    .await?;
    assert_eq!(observed["data"]["source"], json!("observed"));
    assert!(
        observed["data"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "LIVE-BASE")
    );

    // Detach preserves the target process and buffer content.
    let detached = call(
        &service,
        "debug_ui",
        json!({"action": "detach", "handle_id": observe_handle}),
    )
    .await?;
    assert_eq!(detached["data"]["detached"], json!(true));
    assert!(
        process_exists(work.child.id())?,
        "work target must stay alive"
    );
    let still_live = call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "format": "json",
            "code": "return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]"
        }),
    )
    .await?;
    assert_eq!(still_live["result"], json!("LIVE-BASE"));
    let after_detach = call(
        &service,
        "debug_ui",
        json!({"action": "observe", "handle_id": observe_handle}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        after_detach.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("authorization_revoked")),
        "{after_detach}"
    );

    // Input permission edits the target buffer through the dedicated channel.
    let input_grant = call(
        &service,
        "debug_ui",
        json!({
            "action": "request",
            "connection_id": connection_id,
            "permissions": ["observe", "input"],
            "ttl_ms": 60000
        }),
    )
    .await?;
    let input_handle = input_grant["data"]["handle_id"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        &service,
        "debug_ui",
        json!({"action": "attach", "handle_id": input_handle}),
    )
    .await?;
    let receipt = call(
        &service,
        "debug_ui",
        json!({"action": "input", "handle_id": input_handle, "keys": "iLIVE-TYPED<Esc>"}),
    )
    .await?;
    assert_eq!(receipt["data"]["accepted"], json!(true));
    assert_eq!(receipt["data"]["auto_retry"], json!(false));
    let content = call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "format": "json",
            "code": "return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]"
        }),
    )
    .await?;
    assert_eq!(content["result"], json!("LIVE-TYPEDLIVE-BASE"));

    // Revoke during a wait terminates promptly and subsequent input is refused.
    {
        use crate::neovim::NeovimClientTrait;
        let socket = work.socket.clone();
        let revoke_handle = input_handle.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let mut client = crate::neovim::NeovimClient::<tokio::net::UnixStream>::default();
            if client.connect_path(&socket).await.is_ok() {
                let _ = client
                    .execute_lua_bounded(
                        &format!(
                            "require('nvim-mcp.ui').revoke('{revoke_handle}', 'test revoke'); return true"
                        ),
                        Vec::new(),
                        Duration::from_secs(2),
                    )
                    .await;
                let _ = client.disconnect().await;
            }
        });
    }
    let started = std::time::Instant::now();
    let wait_error = call(
        &service,
        "debug_ui",
        json!({
            "action": "wait",
            "handle_id": input_handle,
            "condition": "text_present",
            "text": "NEVER-APPEARS",
            "timeout_ms": 5000
        }),
    )
    .await
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "wait did not terminate promptly after revoke: {:?}",
        started.elapsed()
    );
    assert_eq!(
        wait_error.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("authorization_revoked")),
        "{wait_error}"
    );
    let after_revoke = call(
        &service,
        "debug_ui",
        json!({"action": "input", "handle_id": input_handle, "keys": "X"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        after_revoke.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("authorization_revoked")),
        "{after_revoke}"
    );

    // Reconnecting the same path invalidates old handles.
    let regrant = call(
        &service,
        "debug_ui",
        json!({
            "action": "request",
            "connection_id": connection_id,
            "permissions": ["observe", "input"]
        }),
    )
    .await?;
    let old_handle = regrant["data"]["handle_id"].as_str().unwrap().to_string();
    call(&service, "connect", json!({"target": work.socket})).await?;
    let after_reconnect = call(
        &service,
        "debug_ui",
        json!({"action": "input", "handle_id": old_handle, "keys": "X"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        after_reconnect
            .data
            .as_ref()
            .and_then(|d| d.get("error_type")),
        Some(&json!("authorization_invalidated")),
        "{after_reconnect}"
    );

    service.cancel().await?;
    Ok(())
}

/// U3 compatibility: UI attach, local partial redraw, flush and detach work
/// end to end; detach ends the redraw subscription and leaves no UI consumer.
#[tokio::test]
#[traced_test]
async fn test_u3_ui_attach_partial_redraw_flush_and_detach_cleanup() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let work = start_work_nvim("ui-upgrade-u3")?;
    let connected = call(&service, "connect", json!({"target": work.socket})).await?;
    let connection_id = connected["connection_id"].as_str().unwrap().to_string();

    call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "vim.g.nvim_mcp_ui_auto_decision = 'allow'; vim.api.nvim_buf_set_lines(0, 0, -1, false, {'LIVE-A', 'SECOND'}); return true"
        }),
    )
    .await?;
    let uis_before = call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "return #vim.api.nvim_list_uis()",
            "format": "json"
        }),
    )
    .await?["result"]
        .as_u64()
        .expect("ui count");

    let granted = call(
        &service,
        "debug_ui",
        json!({
            "action": "request",
            "connection_id": connection_id,
            "permissions": ["observe"]
        }),
    )
    .await?;
    let handle_id = granted["data"]["handle_id"].as_str().unwrap().to_string();

    let attached = call(
        &service,
        "debug_ui",
        json!({"action": "attach", "handle_id": handle_id}),
    )
    .await?;
    assert_eq!(attached["data"]["attached"], json!(true), "{attached}");
    assert!(
        attached["data"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "LIVE-A"),
        "{attached}"
    );

    // Local partial redraw: only the first row changes, and the frame is
    // published after the following flush.
    call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "vim.api.nvim_buf_set_lines(0, 0, 1, false, {'LIVE-B'}); return true"
        }),
    )
    .await?;
    let waited = call(
        &service,
        "debug_ui",
        json!({
            "action": "wait",
            "handle_id": handle_id,
            "condition": "text_present",
            "text": "LIVE-B",
            "timeout_ms": 2000
        }),
    )
    .await?;
    assert_eq!(waited["data"]["matched"], json!(true), "{waited}");
    assert!(
        waited["data"]["matched_frame"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "LIVE-B"),
        "{waited}"
    );

    let observed = call(
        &service,
        "debug_ui",
        json!({"action": "observe", "handle_id": handle_id}),
    )
    .await?;
    let lines = observed["data"]["lines"].as_array().unwrap();
    assert!(lines.iter().any(|line| line == "LIVE-B"), "{observed}");
    assert!(lines.iter().any(|line| line == "SECOND"), "{observed}");

    let detached = call(
        &service,
        "debug_ui",
        json!({"action": "detach", "handle_id": handle_id}),
    )
    .await?;
    assert_eq!(detached["data"]["detached"], json!(true), "{detached}");
    assert_eq!(
        detached["data"]["cleanup"]["owned_ui_attached"],
        json!(true),
        "{detached}"
    );
    assert_eq!(
        detached["data"]["cleanup"]["ui_detached"],
        json!(true),
        "{detached}"
    );
    assert_eq!(
        detached["data"]["cleanup"]["detach_error"],
        json!(null),
        "{detached}"
    );

    // The grant is revoked, no client UI consumer remains attached, and the
    // target buffer still holds the updated content.
    let after_detach = call(
        &service,
        "debug_ui",
        json!({"action": "observe", "handle_id": handle_id}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        after_detach.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("authorization_revoked")),
        "{after_detach}"
    );
    let listed = call(&service, "debug_ui", json!({"action": "list"})).await?;
    let grant = find(array(&listed["data"]["grants"]), |grant| {
        grant["handle_id"] == handle_id
    });
    assert_eq!(grant["status"], json!("revoked"), "{listed}");
    let uis_after = call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "return #vim.api.nvim_list_uis()",
            "format": "json"
        }),
    )
    .await?["result"]
        .as_u64()
        .expect("ui count");
    assert_eq!(
        uis_after, uis_before,
        "detach must end the UI subscription without a residual consumer"
    );
    let content = call(
        &service,
        "exec_lua",
        json!({
            "connection_id": connection_id,
            "code": "return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]",
            "format": "json"
        }),
    )
    .await?;
    assert_eq!(content["result"], json!("LIVE-B"));

    service.cancel().await?;
    Ok(())
}

// =============================================================================
// Managed terminal (PTY) and image evidence
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_t058_t061_t062_t064_t068_t073_t074_t075_pty_terminal_and_png_evidence() -> TestResult
{
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "clean",
            "ui_backend": "pty",
            "cols": 80,
            "rows": 24
        }),
    )
    .await?;
    assert_eq!(created["data"]["status"], json!("ready"), "{created}");
    assert_eq!(created["data"]["plan"]["ui_backend"], json!("pty"));
    assert_eq!(
        created["data"]["capabilities"]["supports"]["pty_png"],
        json!(true)
    );
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Initial observation comes from the VT screen independently of RPC.
    let initial = call(
        &service,
        "debug_sandbox",
        json!({ "action": "observe_terminal", "experiment_id": id }),
    )
    .await?;
    assert_eq!(initial["data"]["source"], json!("pty"));
    assert_eq!(initial["data"]["cols"], json!(80));
    assert_eq!(initial["data"]["rows"], json!(24));

    // Type Chinese through the managed PTY and compare with the RPC buffer.
    let input = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "terminal_input",
            "experiment_id": id,
            "keys": "i中文ABC<Esc>"
        }),
    )
    .await?;
    assert_eq!(input["data"]["accepted"], json!(true), "{input}");
    let mut observed_text = String::new();
    for _ in 0..20 {
        let observation = call(
            &service,
            "debug_sandbox",
            json!({ "action": "observe_terminal", "experiment_id": id }),
        )
        .await?;
        observed_text = observation["data"]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if observed_text.contains("中文ABC") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(observed_text.contains("中文ABC"), "{observed_text:?}");
    let buffer_line = run(
        &service,
        &id,
        json!([{ "type": "lua", "code": "return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]" }]),
    )
    .await?;
    assert_eq!(
        buffer_line["data"]["run"]["steps"][0]["result"]["returned"],
        json!("中文ABC")
    );

    // Resize and wait until both the VT parser and Neovim report the new size.
    let resized = call(
        &service,
        "debug_sandbox",
        json!({ "action": "resize", "experiment_id": id, "cols": 120, "rows": 40 }),
    )
    .await?;
    assert_eq!(resized["data"]["resize"]["cols"], json!(120));
    let mut rpc_size = json!(null);
    for _ in 0..30 {
        let report = run(
            &service,
            &id,
            json!([{ "type": "lua", "code": "return tostring(vim.o.columns) .. 'x' .. tostring(vim.o.lines)" }]),
        )
        .await?;
        rpc_size = report["data"]["run"]["steps"][0]["result"]["returned"].clone();
        if rpc_size == json!("120x40") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rpc_size, json!("120x40"));
    let observation = call(
        &service,
        "debug_sandbox",
        json!({ "action": "observe_terminal", "experiment_id": id }),
    )
    .await?;
    assert_eq!(observation["data"]["cols"], json!(120));
    assert_eq!(observation["data"]["rows"], json!(40));

    // Invalid sizes are rejected before allocation and the session stays usable.
    let bad_resize = call(
        &service,
        "debug_sandbox",
        json!({ "action": "resize", "experiment_id": id, "cols": 0, "rows": 24 }),
    )
    .await
    .unwrap_err();
    assert!(
        bad_resize.contains("positive") || bad_resize.contains("dimensions"),
        "{bad_resize}"
    );
    let too_big = call(
        &service,
        "debug_sandbox",
        json!({ "action": "resize", "experiment_id": id, "cols": 1000, "rows": 24 }),
    )
    .await
    .unwrap_err();
    assert!(too_big.contains("exceed"), "{too_big}");
    let still = call(
        &service,
        "debug_sandbox",
        json!({ "action": "observe_terminal", "experiment_id": id }),
    )
    .await?;
    assert_eq!(still["data"]["cols"], json!(120));

    // Explicit recovery sends only the selected control key, once.
    let recovered = call(
        &service,
        "debug_sandbox",
        json!({ "action": "recover", "experiment_id": id, "control_key": "enter" }),
    )
    .await?;
    assert_eq!(recovered["data"]["recovered"]["recovered"], json!(true));
    assert_eq!(
        recovered["data"]["recovered"]["input_replayed"],
        json!(false)
    );
    let bad_recover = call(
        &service,
        "debug_sandbox",
        json!({ "action": "recover", "experiment_id": id, "control_key": "arbitrary text" }),
    )
    .await
    .unwrap_err();
    assert!(bad_recover.contains("control key"), "{bad_recover}");

    // Capture produces a real decoded PNG with source and deterministic metadata.
    let captured = call(
        &service,
        "debug_sandbox",
        json!({ "action": "capture", "experiment_id": id }),
    )
    .await?;
    assert_eq!(captured["data"]["source"], json!("pty_render"));
    assert_eq!(captured["data"]["format"], json!("png"));
    assert_eq!(captured["data"]["width"], json!(120 * 12));
    assert_eq!(captured["data"]["height"], json!(40 * 22));
    let image_id = captured["data"]["image_id"].as_str().unwrap().to_string();
    let metadata = &captured["data"]["metadata"];
    assert_eq!(metadata["visual_pass"], json!(true), "{captured}");
    assert_eq!(metadata["missing_glyphs"], json!([]));
    let metadata_text = metadata.to_string();
    assert!(!metadata_text.contains("中文ABC"));
    assert!(!metadata_text.contains("/var/"));
    assert!(!captured["data"].to_string().contains("iVBOR"));

    // Explicit image content read works only in the owning session.
    let read = service
        .call_tool(request(
            "debug_sandbox",
            json!({ "action": "read_image", "image_id": image_id }),
        ))
        .await?;
    assert!(
        read.content.iter().any(|content| content
            .as_image()
            .is_some_and(|image| image.mime_type == "image/png")),
        "read_image must include MCP image content"
    );
    let other_service = mcp_service().await;
    let cross = call(
        &other_service,
        "debug_sandbox",
        json!({ "action": "read_image", "image_id": image_id }),
    )
    .await
    .unwrap_err();
    assert!(
        cross.message.contains("image") || cross.message.contains("unknown"),
        "{cross}"
    );
    other_service.cancel().await?;

    // Destroy removes the image reference and leaves no child or directory.
    let pid = created["data"]["pid"].as_u64().unwrap() as u32;
    destroy(&service, &id).await?;
    assert!(!process_exists(pid)?, "PTY child must be reaped");
    let after_destroy = call(
        &service,
        "debug_sandbox",
        json!({ "action": "read_image", "image_id": image_id }),
    )
    .await
    .unwrap_err();
    assert!(
        after_destroy.message.contains("image") || after_destroy.message.contains("unknown"),
        "{after_destroy}"
    );
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_t026_t027_t028_t030_t033_t097_screen_wait_and_diff_on_persistent_frames() -> TestResult
{
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/interactive")],
            "plugin_source": "link",
            "ui_backend": "persistent",
            "cols": 50,
            "rows": 10,
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let first_run = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'中文ABC'}); return true" },
            { "type": "screen" },
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'中文ABC', 'hello'}); return true" },
            { "type": "screen_wait", "condition": "text_present", "text": "hello", "timeout_ms": 2000 },
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'changed', 'hello'}); return true" },
            { "type": "screen_wait", "condition": "changed", "since": "WRONG", "timeout_ms": 100 }
        ]),
    )
    .await?;
    // The wrong explicit baseline is a distinguishable error, not a silent latest fallback.
    let report = &first_run["data"]["run"];
    assert_eq!(report["completed"], json!(false), "{first_run}");
    assert_eq!(report["failed_index"], json!(5), "{first_run}");
    let error = &report["steps"][5]["result"];
    assert!(
        matches!(
            error["error_type"].as_str(),
            Some("unknown_frame" | "cross_session_frame" | "cross_experiment_frame")
        ),
        "{first_run}"
    );
    let frame1 = report["steps"][1]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();
    let wait_result = &report["steps"][3]["result"];
    assert_eq!(wait_result["matched"], json!(true));
    assert!(
        wait_result["matched_frame"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "hello"),
        "{wait_result}"
    );

    let second_run = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'中文ABC', 'hello'}); return true" },
            { "type": "screen_wait", "condition": "text_present", "text": "hello", "timeout_ms": 2000 },
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'中文ABC', 'second'}); return true" },
            { "type": "screen_wait", "condition": "next_refresh", "timeout_ms": 2000 },
            { "type": "screen" },
            { "type": "screen_diff", "base": frame1 },
            { "type": "screen_wait", "condition": "text_present", "text": "", "timeout_ms": 100 }
        ]),
    )
    .await?;
    let report2 = &second_run["data"]["run"];
    assert_eq!(report2["completed"], json!(false), "{second_run}");
    assert_eq!(report2["failed_index"], json!(6));
    let empty_error = &report2["steps"][6]["result"];
    assert_eq!(
        empty_error["error_type"],
        json!("empty_text"),
        "{second_run}"
    );
    assert_eq!(report2["steps"][1]["result"]["matched"], json!(true));
    assert_eq!(report2["steps"][3]["result"]["matched"], json!(true));
    let frame2 = report2["steps"][4]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();
    let diff = &report2["steps"][5]["result"];
    assert_eq!(diff["base"], json!(frame1));
    assert_eq!(diff["target"], json!(frame2));
    assert_eq!(diff["text_changed"], json!(true));
    let changed = diff["changed_lines"].as_array().unwrap();
    assert!(
        changed
            .iter()
            .any(|line| line["row"] == json!(1) && line["after"] == json!("second")),
        "{diff}"
    );

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_t099_t051_t052_health_request_branches_and_summary() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    // Invalid and mixed requests are refused before spawning any child.
    let legacy_missing = call(&service, "debug_check_health", json!({ "mode": "clean" }))
        .await
        .unwrap_err();
    assert!(
        legacy_missing.contains("component is required"),
        "{legacy_missing}"
    );
    let empty_summary = call(
        &service,
        "debug_check_health",
        json!({ "experiment_id": "exp-0001", "summary": true, "components": [] }),
    )
    .await
    .unwrap_err();
    assert!(
        empty_summary.contains("non-empty components"),
        "{empty_summary}"
    );
    let mixed = call(
        &service,
        "debug_check_health",
        json!({ "component": "vim.lsp", "summary": true, "components": ["vim.lsp"] }),
    )
    .await
    .unwrap_err();
    assert!(mixed.contains("cannot be combined"), "{mixed}");
    let missing_experiment = call(
        &service,
        "debug_check_health",
        json!({ "mode": "clean", "summary": true, "components": ["vim.lsp"] }),
    )
    .await
    .unwrap_err();
    assert!(
        missing_experiment.contains("experiment_id"),
        "{missing_experiment}"
    );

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

    let summary = call(
        &service,
        "debug_check_health",
        json!({
            "experiment_id": id,
            "summary": true,
            "components": ["vim.lsp", "definitely_missing_component"]
        }),
    )
    .await?;
    assert_eq!(summary["data"]["healthy"], json!(false), "{summary}");
    assert_eq!(
        summary["data"]["summary"]["status"],
        json!("partial_failure"),
        "{summary}"
    );
    let components = summary["data"]["components"].as_array().unwrap();
    assert_eq!(components.len(), 2);
    assert_eq!(components[0]["component"], json!("vim.lsp"));
    assert_eq!(components[1]["status"], json!("not_installed"));
    assert_eq!(components[1]["errors"], json!(0));
    assert!(summary["data"]["plugins"]["lazy_nvim"]["status"].is_string());
    assert!(summary["data"]["diagnostics"].is_array());

    // The clean configuration reports lazy.nvim as not installed while
    // still collecting the requested component.
    let clean = create(&service, json!({ "mode": "clean" })).await?;
    let clean_id = clean["data"]["experiment_id"].as_str().unwrap().to_string();
    let clean_summary = call(
        &service,
        "debug_check_health",
        json!({
            "experiment_id": clean_id,
            "summary": true,
            "components": ["vim.lsp"]
        }),
    )
    .await?;
    assert_eq!(
        clean_summary["data"]["plugins"]["lazy_nvim"]["status"],
        json!("not_installed"),
        "{clean_summary}"
    );
    assert_eq!(
        clean_summary["data"]["components"][0]["status"],
        json!("ok"),
        "{clean_summary}"
    );

    destroy(&service, &clean_id).await?;
    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_t045_t046_overlapping_floats_use_window_identity_zorder_and_actual_screen_rect()
-> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/interactive")],
            "plugin_source": "link",
            "ui_backend": "persistent",
            "cols": 50,
            "rows": 10,
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let opened = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": r#"
local a_buf = vim.api.nvim_create_buf(false, true)
vim.api.nvim_buf_set_lines(a_buf, 0, -1, false, { 'HIDDEN-LOW', 'VISIBLE-LOW' })
vim.g.win_a = vim.api.nvim_open_win(a_buf, false, { relative = 'editor', anchor = 'NW', row = 1, col = 1, width = 18, height = 2, zindex = 10, style = 'minimal' })
local b_buf = vim.api.nvim_create_buf(false, true)
vim.api.nvim_buf_set_lines(b_buf, 0, -1, false, { 'TOP-FLOAT' })
vim.g.win_b = vim.api.nvim_open_win(b_buf, false, { relative = 'editor', anchor = 'NW', row = 1, col = 1, width = 18, height = 1, zindex = 20, style = 'minimal' })
return { a = vim.g.win_a, b = vim.g.win_b }
"# }
        ]),
    )
    .await?;
    let returned = &opened["data"]["run"]["steps"][0]["result"]["returned"];
    let win_a = returned["a"].as_i64().unwrap();
    let win_b = returned["b"].as_i64().unwrap();
    let asserted = run(
        &service,
        &id,
        json!([
            { "type": "screen_assert", "window": win_a, "text": "VISIBLE-LOW" },
            { "type": "screen_assert", "window": win_a, "condition": "text_present", "text": "HIDDEN-LOW", "value": false },
            { "type": "screen_assert", "window": win_a, "path": "visible", "op": "eq", "value": true },
            { "type": "screen_assert", "window": win_a, "path": "occluded_by.0", "op": "eq", "value": win_b },
            { "type": "screen_assert", "window": win_a, "path": "screen.row", "op": "eq", "value": 1 },
            { "type": "screen_assert", "window": win_a, "path": "screen.col", "op": "eq", "value": 1 },
            { "type": "screen_assert", "window": win_b, "text": "TOP-FLOAT" }
        ]),
    )
    .await?;
    assert_eq!(
        asserted["data"]["run"]["completed"],
        json!(true),
        "{asserted}"
    );

    // Fully occluded lower text is not accepted as visible.
    let hidden = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": format!("vim.api.nvim_win_set_config({win_b}, {{ relative = 'editor', anchor = 'NW', row = 1, col = 1, width = 18, height = 2, zindex = 20 }}); return true") },
            { "type": "screen_assert", "window": win_a, "condition": "text_present", "text": "VISIBLE-LOW", "value": true }
        ]),
    )
    .await?;
    assert_eq!(hidden["data"]["run"]["completed"], json!(false), "{hidden}");
    assert_eq!(hidden["data"]["run"]["failed_index"], json!(1), "{hidden}");

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U1: real upstream mini.test fixture (M01-M05, M20)
// =============================================================================

fn run_native_mini(args: &[&str], cwd: &std::path::Path) -> std::process::Output {
    std::process::Command::new(super::sandbox::NVIM_BIN)
        .args(["--headless", "-n", "-i", "NONE"])
        .args(args)
        .current_dir(cwd)
        .env_remove("NVIM")
        .env_remove("NVIM_LISTEN_ADDRESS")
        .env_remove("NVIM_APPNAME")
        .output()
        .expect("run nvim")
}

#[tokio::test]
async fn test_u1_real_upstream_mini_test_native_collection_failure_and_child() -> TestResult {
    let _serial = serial();
    let dir = token_dir("mini-upstream-u1");
    let root = dir.path();
    let plugin = fixture("debug/plugins/mini-test-upstream");
    let module_dir = root.join("work");
    std::fs::create_dir_all(module_dir.join("lua"))?;
    std::fs::write(module_dir.join("lua/u1_mod.lua"), "return { value = 41 }\n")?;

    let init = root.join("init.lua");
    std::fs::write(
        &init,
        format!(
            "vim.opt.runtimepath:prepend('{}')\nvim.opt.runtimepath:append('{}')\nlocal mt = require('mini.test')\nmt.setup({{ silent = true }})\n",
            plugin.replace('\\', "/"),
            module_dir.display().to_string().replace('\\', "/")
        ),
    )?;

    // M01 + M03: a file using MiniTest.new_set() collects one passing case
    // that requires a local module from the experiment runtimepath.
    let one = root.join("one_pass.lua");
    std::fs::write(
        &one,
        "local T = MiniTest.new_set()\nT['passes with local module'] = function()\n  MiniTest.expect.equality(MiniTest.config.silent, true)\n  local mod = require('u1_mod')\n  MiniTest.expect.equality(mod.value + 1, 42)\nend\nreturn T\n",
    )?;
    let output = run_native_mini(
        &[
            "-u",
            init.to_str().unwrap(),
            "-c",
            &format!(
                "lua require('mini.test').run_file('{}')",
                one.display().to_string().replace('\\', "/")
            ),
        ],
        root,
    );
    assert!(
        output.status.success(),
        "M01/M03 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Total number of cases:") || stdout.contains("1 case"));
    assert!(stdout.contains("Fails (0)"), "{stdout}");

    // M04: equality failure includes both values.
    let fail = root.join("fail.lua");
    std::fs::write(
        &fail,
        "local T = MiniTest.new_set()\nT['fails'] = function()\n  MiniTest.expect.equality(1, 2)\nend\nreturn T\n",
    )?;
    let output = run_native_mini(
        &[
            "-u",
            init.to_str().unwrap(),
            "-c",
            &format!(
                "lua require('mini.test').run_file('{}')",
                fail.display().to_string().replace('\\', "/")
            ),
        ],
        root,
    );
    assert!(!output.status.success(), "M04 must exit non-zero");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Left:  1") && stdout.contains("Right: 2"),
        "{stdout}"
    );

    // M05: a child Neovim has a different PID and stops cleanly.
    let child_spec = root.join("child.lua");
    std::fs::write(
        &child_spec,
        "local T = MiniTest.new_set()\nT['child'] = function()\n  local child = MiniTest.new_child_neovim()\n  child.start()\n  local pid = child.lua_get('vim.fn.getpid()')\n  child.stop()\n  MiniTest.expect.equality(type(pid), 'number')\n  MiniTest.expect.equality(pid ~= vim.fn.getpid(), true)\nend\nreturn T\n",
    )?;
    let output = run_native_mini(
        &[
            "-u",
            init.to_str().unwrap(),
            "-c",
            &format!(
                "lua require('mini.test').run_file('{}')",
                child_spec.display().to_string().replace('\\', "/")
            ),
        ],
        root,
    );
    assert!(
        output.status.success(),
        "M05 failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // M20: native multi-file suite with one pass and one failure exits
    // non-zero and names the failing case.
    let tests_dir = root.join("suite").join("tests");
    std::fs::create_dir_all(&tests_dir)?;
    std::fs::write(
        tests_dir.join("test_a.lua"),
        "local T = MiniTest.new_set()\nT['alpha passes'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
    )?;
    std::fs::write(
        tests_dir.join("test_b.lua"),
        "local T = MiniTest.new_set()\nT['beta fails'] = function() MiniTest.expect.equality(1, 2) end\nreturn T\n",
    )?;
    let suite_init = root.join("suite_init.lua");
    std::fs::write(
        &suite_init,
        format!(
            "vim.opt.runtimepath:prepend('{}')\nlocal mt = require('mini.test')\nmt.setup({{ silent = true }})\nmt.run()\n",
            plugin.replace('\\', "/")
        ),
    )?;
    let output = run_native_mini(&["-u", suite_init.to_str().unwrap()], &root.join("suite"));
    assert!(!output.status.success(), "M20 requires non-zero exit");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("beta fails"), "{combined}");
    assert!(combined.contains("Total number of cases:"), "{combined}");

    // The vendored source is the fixed upstream commit, not the simplified
    // test-fixture stub.
    let vendored =
        std::fs::read_to_string(std::path::Path::new(&plugin).join("lua/mini/test.lua"))?;
    assert!(vendored.contains("*mini.test* Test Neovim plugins"));
    assert!(vendored.contains("MiniTest.new_child_neovim = function"));
    let stub = std::fs::read_to_string(fixture("debug/plugins/test-fixture/lua/mini/test.lua"))?;
    assert!(!stub.contains("MiniTest.new_child_neovim"));
    let upstream = std::fs::read_to_string(std::path::Path::new(&plugin).join("UPSTREAM.md"))?;
    assert!(upstream.contains("40384662369322a4f7dfa9323f91e8b0b17b33f0"));
    Ok(())
}

// =============================================================================
// U2: mini execution, selection and event protocol (M06-M17, P01-P25)
// =============================================================================

fn u2_project() -> std::result::Result<(tempfile::TempDir, String), Box<dyn std::error::Error>> {
    let project = token_dir("u2-mini-project");
    let root = project.path();
    let tests = root.join("tests");
    std::fs::create_dir_all(tests.join("nested"))?;
    std::fs::write(
        tests.join("test_behavior.lua"),
        r#"local T = MiniTest.new_set()
local Left = MiniTest.new_set()
local Right = MiniTest.new_set()
Left['leaf'] = function() MiniTest.expect.equality(1, 1) end
Right['leaf'] = function() MiniTest.expect.equality(2, 2) end
T['left'] = Left
T['right'] = Right
local pre_once_count = 0
local once = MiniTest.new_set({ hooks = { pre_once = function() pre_once_count = pre_once_count + 1 end } })
once['first sees once'] = function() MiniTest.expect.equality(pre_once_count, 1) end
once['second sees once'] = function() MiniTest.expect.equality(pre_once_count, 1) end
T['once hooks'] = once
local state = 7
local reset = MiniTest.new_set({ hooks = { pre_case = function() state = 0 end } })
reset['first changes'] = function() state = 99; MiniTest.expect.equality(state, 99) end
reset['second sees reset'] = function() MiniTest.expect.equality(state, 0) end
T['pre_case'] = reset
local opened = true
local cleanup = MiniTest.new_set({ hooks = { post_case = function() opened = false end } })
cleanup['first fails'] = function() opened = true; error('first fails') end
cleanup['second is clean'] = function() MiniTest.expect.equality(opened, false) end
T['post_case'] = cleanup
local once_post = MiniTest.new_set({ hooks = { post_once = function()
  local file = io.open('m11_post_once.txt', 'a')
  if file then file:write('x'); file:close() end
end } })
once_post['a'] = function() MiniTest.expect.equality(1, 1) end
once_post['b'] = function() MiniTest.expect.equality(2, 2) end
T['post_once'] = once_post
local skipping = MiniTest.new_set()
skipping['skip body'] = function()
  MiniTest.skip('skip reason body')
  local file = io.open('m12_after_skip.txt', 'w')
  if file then file:write('ran'); file:close() end
end
T['skip body'] = skipping
local hook_skip = MiniTest.new_set({ hooks = { pre_case = function() MiniTest.skip('skip reason hook') end } })
hook_skip['body'] = function()
  local file = io.open('m13_body.txt', 'w')
  if file then file:write('ran'); file:close() end
end
T['hook skip'] = hook_skip
T['ordinary note'] = function()
  MiniTest.add_note('Skip test')
  MiniTest.expect.equality(1, 1)
end
T['async wait'] = function()
  local done, value = false, nil
  vim.schedule(function() value = 41; done = true end)
  MiniTest.expect.equality(vim.wait(2000, function() return done end, 10), true)
  MiniTest.expect.equality(value + 1, 42)
end
local attempts = {}
local retrying = MiniTest.new_set({ parametrize = { { 'x' } }, n_retry = 2 })
retrying['retry'] = function(key)
  attempts[key] = (attempts[key] or 0) + 1
  if attempts[key] == 1 then error('first attempt') end
  MiniTest.expect.equality(attempts[key], 2)
end
T['retry'] = retrying
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_params.lua"),
        r#"local T = MiniTest.new_set()
local P1 = MiniTest.new_set({ parametrize = { { 1 }, { 2 } } })
P1['second fails'] = function(value)
  if value == 2 then error('param 2 failed') end
end
T['params'] = P1
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_dup.lua"),
        r#"local T = MiniTest.new_set()
local P = MiniTest.new_set({ parametrize = { { 1 }, { 1 } } })
P['same'] = function() end
T['group'] = P
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_location.lua"),
        r#"local T = MiniTest.new_set()
T['loc pass'] = function()
  local value = 7
  MiniTest.expect.equality(value, 7)
end

local P = MiniTest.new_set({ parametrize = { { 1 }, { 2 } } })
P['loc params'] = function(value)
  MiniTest.expect.equality(value, value)
end
T['params'] = P
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_mixed.lua"),
        r#"local T = MiniTest.new_set()
T['one pass'] = function() MiniTest.expect.equality(1, 1) end
T['two fail'] = function() MiniTest.expect.equality(1, 2) end
T['three skip'] = function() MiniTest.skip('not now') end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_all_skip.lua"),
        r#"local T = MiniTest.new_set()
T['skips'] = function() MiniTest.skip('all skipped') end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_noise.lua"),
        r#"local T = MiniTest.new_set()
T['noisy fail'] = function()
  print('\27[1mSuccess: 1\27[0m')
  print('{"pass":1,"fail":0}')
  error('real failure wins')
end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_names.lua"),
        "local T = MiniTest.new_set()\nT['用例\"引号\"\\n换行'] = function() error('名称失败') end\nreturn T\n",
    )?;
    std::fs::write(
        tests.join("test_conflict.lua"),
        r#"local real_cmd = vim.cmd
vim.cmd = function(...)
  local args = { ... }
  local first = tostring(args[1] or '')
  if first:find('cquit 1', 1, true) then return real_cmd('qa!') end
  return real_cmd(...)
end
local T = MiniTest.new_set()
T['fails with zero exit'] = function() error('conflict fail') end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_three_fails.lua"),
        r#"local T = MiniTest.new_set()
local function fail(name)
  local file = io.open('p24_count.txt', 'a')
  if file then file:write('x\n'); file:close() end
  error(name)
end
T['fail one'] = function() fail('one') end
T['fail two'] = function() fail('two') end
T['fail three'] = function() fail('three') end
return T
"#,
    )?;
    std::fs::write(tests.join("test_load_error.lua"), "error('u2 load boom')\n")?;
    std::fs::write(tests.join("helper.lua"), "return { helper = true }\n")?;
    std::fs::write(
        tests.join("test_one.lua"),
        "local T = MiniTest.new_set()\nT['one'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
    )?;
    std::fs::write(
        tests.join("nested/test_two.lua"),
        "local T = MiniTest.new_set()\nT['two'] = function() MiniTest.expect.equality(2, 2) end\nreturn T\n",
    )?;
    let project_path = root.display().to_string();
    Ok((project, project_path))
}

#[tokio::test]
async fn test_u2_mini_events_hooks_and_selection() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let (project, project_path) = u2_project()?;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/mini-test-upstream"), project_path],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // M06-M15, M16: hook behavior, skips, notes, async wait and retries.
    let behavior = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_behavior.lua" }),
    )
    .await?;
    let data = &behavior["data"];
    assert_eq!(data["runner"], json!("mini"), "{behavior}");
    assert_eq!(data["complete"], json!(true), "{behavior}");
    assert_eq!(data["counts"]["fail"], json!(1), "{behavior}");
    assert_eq!(data["counts"]["skip"], json!(2), "{behavior}");
    assert_eq!(data["counts"]["pass"], json!(12), "{behavior}");
    let cases = array(&data["cases"]);
    assert_eq!(cases.len(), 15, "{behavior}");
    let ids: std::collections::HashSet<_> = cases
        .iter()
        .filter_map(|case| case["id"].as_str())
        .collect();
    assert_eq!(
        ids.len(),
        cases.len(),
        "case ids must be unique: {behavior}"
    );
    for needle in ["left | leaf", "right | leaf", "ordinary note", "retry"] {
        assert!(
            cases
                .iter()
                .any(|case| case["id"].as_str().is_some_and(|id| id.contains(needle))),
            "missing case {needle}: {behavior}"
        );
    }
    let failures = array(&data["failures"]);
    assert_eq!(failures.len(), 1, "{behavior}");
    assert!(
        failures[0]["name"]
            .as_str()
            .unwrap()
            .contains("first fails")
    );
    let skips = array(&data["skips"]);
    let reasons: Vec<&str> = skips
        .iter()
        .filter_map(|skip| skip["reason"].as_str())
        .collect();
    assert!(reasons.contains(&"skip reason body"), "{behavior}");
    assert!(reasons.contains(&"skip reason hook"), "{behavior}");
    let notes = array(&data["notes"]);
    assert!(
        notes.iter().any(|note| note["name"]
            .as_str()
            .is_some_and(|name| name.contains("ordinary note"))
            && note["notes"] == json!(["Skip test"])),
        "{behavior}"
    );

    // Check markers left by skipped tests and post_once exactly once.
    let markers = run(
        &service,
        &id,
        json!([
            { "type": "assert", "lua": "vim.fn.filereadable('m12_after_skip.txt') == 0", "op": "eq", "value": true },
            { "type": "assert", "lua": "vim.fn.filereadable('m13_body.txt') == 0", "op": "eq", "value": true },
            { "type": "assert", "lua": "vim.fn.filereadable('m11_post_once.txt') == 1 and #vim.fn.readfile('m11_post_once.txt') == 1", "op": "eq", "value": true }
        ]),
    )
    .await?;
    assert_eq!(
        markers["data"]["run"]["completed"],
        json!(true),
        "{markers}"
    );

    // M17: load error reports source file and message.
    let load_error = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "runner": "mini", "file": "tests/test_load_error.lua" }),
    )
    .await?;
    assert_eq!(load_error["data"]["status"], json!("error"), "{load_error}");
    assert_eq!(
        load_error["data"]["reason"],
        json!("load_error"),
        "{load_error}"
    );
    assert_eq!(load_error["data"]["counts"]["error"], json!(1));
    let failure = &array(&load_error["data"]["failures"])[0];
    assert!(
        failure["name"]
            .as_str()
            .unwrap()
            .contains("test_load_error.lua")
    );
    assert!(failure["output"].as_str().unwrap().contains("u2 load boom"));

    // P05: suite collects tests/**/test_*.lua and excludes helper files.
    let suite_project = token_dir("u2-suite-project");
    let suite_tests = suite_project.path().join("tests");
    std::fs::create_dir_all(suite_tests.join("nested"))?;
    std::fs::write(
        suite_tests.join("test_one.lua"),
        "local T = MiniTest.new_set()\nT['one'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
    )?;
    std::fs::write(
        suite_tests.join("nested/test_two.lua"),
        "local T = MiniTest.new_set()\nT['two'] = function() MiniTest.expect.equality(2, 2) end\nreturn T\n",
    )?;
    std::fs::write(suite_tests.join("helper.lua"), "return { helper = true }\n")?;
    let suite_path = suite_project.path().display().to_string();
    let suite_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/mini-test-upstream"), suite_path],
            "confirm_trusted": true
        }),
    )
    .await?;
    let suite_id = suite_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let suite = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": suite_id,
            "runner": "mini",
            "scope": "suite",
            "project_dir": suite_path
        }),
    )
    .await?;
    let suite_cases = array(&suite["data"]["cases"]);
    let suite_names: Vec<&str> = suite_cases
        .iter()
        .filter_map(|case| case["id"].as_str())
        .collect();
    assert_eq!(suite_names.len(), 2, "{suite}");
    assert_eq!(suite["data"]["counts"]["pass"], json!(2), "{suite}");
    assert!(
        suite_names.iter().any(|id| id.contains("test_one.lua")),
        "{suite}"
    );
    assert!(
        suite_names.iter().any(|id| id.contains("test_two.lua")),
        "{suite}"
    );
    assert!(
        !suite_names.iter().any(|id| id.contains("helper.lua")),
        "{suite}"
    );
    assert_eq!(suite["data"]["counts"]["total"], json!(suite_names.len()));
    destroy(&service, &suite_id).await?;

    // P04: specifying one file only runs that file.
    let single = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_one.lua" }),
    )
    .await?;
    assert_eq!(single["data"]["counts"]["pass"], json!(1), "{single}");
    assert_eq!(array(&single["data"]["cases"]).len(), 1);

    // P06: select exactly the second parametrized case by id.
    let params = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_params.lua" }),
    )
    .await?;
    assert_eq!(params["data"]["counts"]["pass"], json!(1), "{params}");
    assert_eq!(params["data"]["counts"]["fail"], json!(1), "{params}");
    let param_cases = array(&params["data"]["cases"]);
    assert_eq!(param_cases.len(), 2, "{params}");
    assert_ne!(param_cases[0]["id"], param_cases[1]["id"], "{params}");
    let second_id = param_cases
        .iter()
        .find(|case| case["args"] == json!([2]))
        .and_then(|case| case["id"].as_str())
        .expect("second parametrized id")
        .to_string();
    let selected = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "mini",
            "scope": "case",
            "file": "tests/test_params.lua",
            "case_id": second_id
        }),
    )
    .await?;
    assert_eq!(selected["data"]["counts"]["total"], json!(1), "{selected}");
    assert_eq!(selected["data"]["counts"]["fail"], json!(1), "{selected}");
    assert_eq!(selected["data"]["counts"]["pass"], json!(0), "{selected}");
    assert!(
        array(&selected["data"]["failures"])[0]["name"]
            .as_str()
            .unwrap()
            .contains("args")
    );

    // P07: duplicate id is rejected with candidate list.
    let dup_run = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_dup.lua" }),
    )
    .await?;
    let dup_id = array(&dup_run["data"]["cases"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ambiguous = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "mini",
            "scope": "case",
            "file": "tests/test_dup.lua",
            "case_id": dup_id
        }),
    )
    .await?;
    assert_eq!(ambiguous["data"]["status"], json!("error"), "{ambiguous}");
    assert_eq!(
        ambiguous["data"]["reason"],
        json!("selection_error"),
        "{ambiguous}"
    );
    assert_eq!(
        array(&ambiguous["data"]["selection"]["candidates"]).len(),
        2,
        "{ambiguous}"
    );

    // P08: missing case id is zero matches, never a full-suite fallback.
    let missing = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "mini",
            "scope": "case",
            "file": "tests/test_params.lua",
            "case_id": "does-not-exist"
        }),
    )
    .await?;
    assert_eq!(missing["data"]["status"], json!("empty"), "{missing}");
    assert_eq!(missing["data"]["reason"], json!("no_match"), "{missing}");
    assert_eq!(missing["data"]["counts"]["total"], json!(0), "{missing}");

    // P09-P12: at_location on a function body span, parameters, blank line
    // and line zero validation.
    let location_source = std::fs::read_to_string(project.path().join("tests/test_location.lua"))?;
    let location_lines: Vec<&str> = location_source.lines().collect();
    let body_line = location_lines
        .iter()
        .position(|line| line.contains("local value = 7"))
        .unwrap()
        + 1;
    let params_line = location_lines
        .iter()
        .position(|line| line.contains("MiniTest.expect.equality(value, value)"))
        .unwrap()
        + 1;
    let blank_line = location_lines
        .iter()
        .position(|line| line.trim().is_empty())
        .unwrap()
        + 1;
    let at_body = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "mini",
            "scope": "at_location",
            "file": "tests/test_location.lua",
            "line": body_line
        }),
    )
    .await?;
    assert_eq!(at_body["data"]["counts"]["pass"], json!(1), "{at_body}");
    assert_eq!(at_body["data"]["counts"]["total"], json!(1), "{at_body}");
    let at_params = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "mini",
            "scope": "at_location",
            "file": "tests/test_location.lua",
            "line": params_line
        }),
    )
    .await?;
    assert_eq!(at_params["data"]["counts"]["pass"], json!(2), "{at_params}");
    assert_eq!(
        at_params["data"]["counts"]["total"],
        json!(2),
        "{at_params}"
    );
    let at_blank = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "mini",
            "scope": "at_location",
            "file": "tests/test_location.lua",
            "line": blank_line
        }),
    )
    .await?;
    assert_eq!(at_blank["data"]["status"], json!("empty"), "{at_blank}");
    assert_eq!(at_blank["data"]["reason"], json!("no_match"), "{at_blank}");
    let at_zero = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "mini",
            "scope": "at_location",
            "file": "tests/test_location.lua",
            "line": 0
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        at_zero.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("invalid_test_request")),
        "{at_zero}"
    );
    assert!(at_zero.message.contains("line must be 1 or greater"));

    // P13: old request without file fails explicitly.
    let no_file = call(&service, "debug_run_tests", json!({ "experiment_id": id }))
        .await
        .unwrap_err();
    assert!(
        no_file.message.contains("file is required"),
        "{}",
        no_file.message
    );

    // P14: non-mini suite step is rejected and later steps do not execute.
    let rejected = run(
        &service,
        &id,
        json!([
            { "type": "tests", "runner": "lua", "scope": "suite", "project_dir": "." },
            { "type": "lua", "code": "local f = io.open('p14_sentinel.txt', 'w'); if f then f:write('ran'); f:close() end; return true" }
        ]),
    )
    .await?;
    assert_eq!(rejected["data"]["run"]["completed"], json!(false));
    assert_eq!(rejected["data"]["run"]["failed_index"], json!(0));
    assert_eq!(step_status(&rejected["data"]["run"], 0), "error");
    let sentinel = run(
        &service,
        &id,
        json!([{ "type": "assert", "lua": "vim.fn.filereadable('p14_sentinel.txt') == 0", "op": "eq", "value": true }]),
    )
    .await?;
    assert_eq!(sentinel["data"]["run"]["completed"], json!(true));

    // P15/P22: mixed pass/fail/skip and all-skip.
    let mixed = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_mixed.lua" }),
    )
    .await?;
    assert_eq!(mixed["data"]["counts"]["total"], json!(3), "{mixed}");
    assert_eq!(mixed["data"]["counts"]["pass"], json!(1));
    assert_eq!(mixed["data"]["counts"]["fail"], json!(1));
    assert_eq!(mixed["data"]["counts"]["skip"], json!(1));
    assert_eq!(mixed["data"]["status"], json!("failed"), "{mixed}");
    let mixed_step = run(
        &service,
        &id,
        json!([{ "type": "tests", "file": "tests/test_mixed.lua" }]),
    )
    .await?;
    assert_eq!(step_status(&mixed_step["data"]["run"], 0), "failed");
    assert_eq!(
        mixed_step["data"]["run"]["steps"][0]["result"]["counts"]["total"],
        json!(3)
    );
    let all_skip = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_all_skip.lua" }),
    )
    .await?;
    assert_eq!(all_skip["data"]["counts"]["pass"], json!(0), "{all_skip}");
    assert_eq!(all_skip["data"]["status"], json!("skipped"), "{all_skip}");
    assert_eq!(
        all_skip["data"]["reason"],
        json!("all_skipped"),
        "{all_skip}"
    );
    let all_skip_step = run(
        &service,
        &id,
        json!([{ "type": "tests", "file": "tests/test_all_skip.lua" }]),
    )
    .await?;
    assert_eq!(step_status(&all_skip_step["data"]["run"], 0), "failed");

    // P16/P17: stdout noise and special case names do not corrupt events.
    let noise = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_noise.lua" }),
    )
    .await?;
    assert_eq!(noise["data"]["counts"]["fail"], json!(1), "{noise}");
    assert_eq!(noise["data"]["counts"]["pass"], json!(0), "{noise}");
    assert_eq!(noise["data"]["status"], json!("failed"), "{noise}");
    let names = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_names.lua" }),
    )
    .await?;
    let name = array(&names["data"]["failures"])[0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(name.contains("用例") && name.contains("引号"), "{name}");
    assert!(name.contains("\\n"), "{name}");

    // P25: failure summary with exit code 0 stays failed and records conflict
    // in both the direct tool and a replay tests step.
    let conflict_zero = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_conflict.lua" }),
    )
    .await?;
    assert_eq!(
        conflict_zero["data"]["exit_code"],
        json!(0),
        "{conflict_zero}"
    );
    assert_eq!(conflict_zero["data"]["counts"]["fail"], json!(1));
    assert_eq!(conflict_zero["data"]["status"], json!("failed"));
    assert_eq!(
        conflict_zero["data"]["exit_code_conflict"],
        json!(true),
        "{conflict_zero}"
    );
    let conflict_step = run(
        &service,
        &id,
        json!([{ "type": "tests", "file": "tests/test_conflict.lua" }]),
    )
    .await?;
    assert_eq!(step_status(&conflict_step["data"]["run"], 0), "failed");
    assert_eq!(
        conflict_step["data"]["run"]["steps"][0]["result"]["exit_code_conflict"],
        json!(true),
        "{conflict_step}"
    );

    // P23: empty suite is explicit zero cases and not a success.
    let empty_project = token_dir("u2-empty-project");
    std::fs::create_dir_all(empty_project.path().join("tests"))?;
    let empty_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                fixture("debug/plugins/mini-test-upstream"),
                empty_project.path().display().to_string()
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let empty_id = empty_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let empty = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": empty_id,
            "runner": "mini",
            "scope": "suite",
            "project_dir": empty_project.path().display().to_string()
        }),
    )
    .await?;
    assert_eq!(empty["data"]["counts"]["total"], json!(0), "{empty}");
    assert_eq!(empty["data"]["status"], json!("empty"), "{empty}");
    assert_eq!(empty["data"]["reason"], json!("zero_cases"), "{empty}");
    destroy(&service, &empty_id).await?;

    // P24: read-only run_id pagination does not execute tests.
    let paged_run = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "file": "tests/test_three_fails.lua",
            "limit": 2
        }),
    )
    .await?;
    let run_id = paged_run["data"]["run_id"].as_str().unwrap().to_string();
    assert_eq!(paged_run["page"]["returned"], json!(2), "{paged_run}");
    assert_eq!(paged_run["page"]["total"], json!(3), "{paged_run}");
    assert_eq!(paged_run["page"]["next_cursor"], json!(2), "{paged_run}");
    let next = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "run_id": run_id,
            "cursor": 2,
            "limit": 2
        }),
    )
    .await?;
    assert_eq!(next["data"]["read_only"], json!(true), "{next}");
    assert_eq!(next["page"]["returned"], json!(1), "{next}");
    assert!(
        array(&next["data"]["failures"])[0]["name"]
            .as_str()
            .unwrap()
            .contains("fail three"),
        "{next}"
    );
    assert_eq!(next["data"]["counts"]["total"], json!(3), "{next}");
    let rejected_combo = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "run_id": run_id,
            "file": "tests/test_three_fails.lua"
        }),
    )
    .await
    .unwrap_err();
    assert!(
        rejected_combo.message.contains("read-only"),
        "{}",
        rejected_combo.message
    );
    let counter = run(
        &service,
        &id,
        json!([{ "type": "assert", "lua": "#vim.fn.readfile('p24_count.txt') == 3", "op": "eq", "value": true }]),
    )
    .await?;
    assert_eq!(
        counter["data"]["run"]["completed"],
        json!(true),
        "{counter}"
    );

    // P01/P02/P03: old file-only requests preserve auto detection and
    // existing lua/plenary behavior.
    let auto_mini = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_one.lua" }),
    )
    .await?;
    assert_eq!(auto_mini["data"]["runner"], json!("mini"), "{auto_mini}");
    assert_eq!(auto_mini["data"]["scope"], json!("file"));
    assert!(auto_mini["data"]["counts"].is_object());

    destroy(&service, &id).await?;
    service.cancel().await?;
    drop(project);
    Ok(())
}

// =============================================================================
// U3: process ownership and isolation (S01-S20, X01-X15)
// =============================================================================

#[tokio::test]
async fn test_u3_process_tree_deadlines_isolation_and_residuals() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    // Project used by file-scope runs.
    let project = token_dir("u3-project");
    let tests = project.path().join("tests");
    std::fs::create_dir_all(&tests)?;
    std::fs::write(
        tests.join("test_env.lua"),
        r#"local T = MiniTest.new_set()
T['private env'] = function()
  MiniTest.expect.equality(vim.env.NVIM, nil)
  MiniTest.expect.equality(vim.env.NVIM_LISTEN_ADDRESS, nil)
  MiniTest.expect.equality(vim.fn.stdpath('config'):find('nvim-mcp-dbg-', 1, true) ~= nil, true)
end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_hang_after_first.lua"),
        r#"local T = MiniTest.new_set()
T['first passes'] = function() MiniTest.expect.equality(1, 1) end
T['second hangs'] = function() vim.wait(30000, function() return false end, 50) end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_no_finish.lua"),
        r#"local T = MiniTest.new_set()
T['exits early'] = function() vim.cmd('qa!') end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_exit_nonzero.lua"),
        r#"local real_cmd = vim.cmd
vim.cmd = function(...)
  local args = { ... }
  local first = tostring(args[1] or '')
  if first:find('qa!', 1, true) then return real_cmd('cquit 3') end
  return real_cmd(...)
end
local T = MiniTest.new_set()
T['passes'] = function() MiniTest.expect.equality(1, 1) end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_child_hang.lua"),
        r#"local T = MiniTest.new_set()
T['spawns child then hangs'] = function()
  local child = MiniTest.new_child_neovim()
  child.start()
  local pid = child.lua_get('vim.fn.getpid()')
  local file = io.open('x08_child.pid', 'w')
  if file then file:write(tostring(pid)); file:close() end
  vim.wait(60000, function() return false end, 50)
end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_noisy.lua"),
        r#"local T = MiniTest.new_set()
T['writes lots of output'] = function()
  io.stdout:write(string.rep('x', 2 * 1024 * 1024))
  io.stdout:flush()
  io.stderr:write(string.rep('y', 2 * 1024 * 1024))
  io.stderr:flush()
end
return T
"#,
    )?;
    let pass_file = token_dir("u3-pass");
    let pass_path = pass_file.path().join("pass_mini.lua");
    std::fs::write(
        &pass_path,
        "local T = MiniTest.new_set()\nT['passes'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
    )?;

    let project_path = project.path().display().to_string();
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/mini-test-upstream"), project_path],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    // S13/S14: the test child does not inherit NVIM addresses and uses the
    // private XDG config.
    let env = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_env.lua" }),
    )
    .await?;
    assert_eq!(env["data"]["counts"]["pass"], json!(1), "{env}");

    // S09: traversal / outside file is rejected and the sentinel is untouched.
    let sentinel_dir = token_dir("u3-sentinel");
    let sentinel = sentinel_dir.path().join("outside.lua");
    std::fs::write(&sentinel, "return { secret = true }\n")?;
    let outside = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": sentinel.display().to_string() }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        outside.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("invalid_test_request")),
        "{outside}"
    );
    assert_eq!(
        std::fs::read_to_string(&sentinel)?,
        "return { secret = true }\n"
    );

    // X03: first case completion is kept when the second case hangs.
    let hang_started = std::time::Instant::now();
    let hang = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "file": "tests/test_hang_after_first.lua",
            "timeout_ms": 500
        }),
    )
    .await?;
    assert!(hang_started.elapsed() < Duration::from_secs(5));
    assert_eq!(hang["data"]["status"], json!("timeout"), "{hang}");
    assert_eq!(hang["data"]["complete"], json!(false), "{hang}");
    assert_eq!(hang["data"]["counts"]["pass"], json!(1), "{hang}");
    assert!(
        array(&hang["data"]["incomplete_reasons"])
            .iter()
            .any(|reason| reason.as_str().is_some_and(|r| r.contains("case 2"))),
        "{hang}"
    );

    // X05: process exits without finish -> protocol incomplete.
    let no_finish = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_no_finish.lua" }),
    )
    .await?;
    assert_eq!(
        no_finish["data"]["status"],
        json!("incomplete"),
        "{no_finish}"
    );
    assert_eq!(
        no_finish["data"]["reason"],
        json!("incomplete_events"),
        "{no_finish}"
    );

    // X06: all pass then non-zero exit is reported as abnormal, not success.
    let abnormal = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_exit_nonzero.lua" }),
    )
    .await?;
    assert_eq!(abnormal["data"]["exit_code"], json!(3), "{abnormal}");
    assert_eq!(abnormal["data"]["status"], json!("error"), "{abnormal}");
    assert_eq!(
        abnormal["data"]["reason"],
        json!("abnormal_exit"),
        "{abnormal}"
    );
    assert_eq!(abnormal["data"]["complete"], json!(false), "{abnormal}");

    // X08/X20: a child holding the pipes is reaped with the parent, while an
    // unrelated Neovim stays alive.
    let unrelated = std::process::Command::new(super::sandbox::NVIM_BIN)
        .args([
            "--headless",
            "--clean",
            "-n",
            "-i",
            "NONE",
            "--listen",
            "127.0.0.1:0",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let unrelated_pid = unrelated.id();
    let child_timeout = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "file": "tests/test_child_hang.lua",
            "timeout_ms": 1000
        }),
    )
    .await?;
    assert_eq!(
        child_timeout["data"]["status"],
        json!("timeout"),
        "{child_timeout}"
    );
    let child_gone = run(
        &service,
        &id,
        json!([{
            "type": "assert",
            "lua": "vim.wait(1000, function() local lines = vim.fn.readfile('x08_child.pid'); if #lines == 0 then return false end; vim.fn.system({'kill', '-0', tostring(lines[1])}); return vim.v.shell_error ~= 0 end)",
            "op": "eq",
            "value": true
        }]),
    )
    .await?;
    assert_eq!(
        child_gone["data"]["run"]["completed"],
        json!(true),
        "{child_gone}"
    );
    assert!(
        process_exists(unrelated_pid)?,
        "unrelated Neovim was killed"
    );
    let _ = unrelated.id();
    #[cfg(unix)]
    unsafe {
        libc::kill(unrelated_pid as i32, libc::SIGKILL);
    }

    // X10/X12: large output is drained and bounded; an unwritable archive
    // path yields a warning and no fabricated report_path.
    let noisy = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_noisy.lua" }),
    )
    .await?;
    assert_eq!(noisy["data"]["status"], json!("passed"), "{noisy}");
    assert!(
        noisy["data"]["stdout_tail"].as_str().unwrap().len() <= 2100,
        "stdout tail must be bounded: {noisy}"
    );

    // X13: a replay tests step timeout keeps later sentinel steps unexecuted.
    let replay_timeout = run(
        &service,
        &id,
        json!([
            { "type": "tests", "file": "tests/test_hang_after_first.lua", "timeout_ms": 500 },
            { "type": "lua", "code": "local f = io.open('x13_sentinel.txt', 'w'); if f then f:write('ran'); f:close() end; return true" }
        ]),
    )
    .await?;
    assert_eq!(replay_timeout["data"]["run"]["completed"], json!(false));
    assert_eq!(step_status(&replay_timeout["data"]["run"], 0), "timeout");
    let replay_sentinel = run(
        &service,
        &id,
        json!([{ "type": "assert", "lua": "vim.fn.filereadable('x13_sentinel.txt') == 0", "op": "eq", "value": true }]),
    )
    .await?;
    assert_eq!(replay_sentinel["data"]["run"]["completed"], json!(true));

    // S16/S19: run ids are bound to their experiment and expire with it.
    let second = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/mini-test-upstream"), project_path],
            "confirm_trusted": true
        }),
    )
    .await?;
    let second_id = second["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let first_run = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_env.lua" }),
    )
    .await?;
    let run_id = first_run["data"]["run_id"].as_str().unwrap().to_string();
    let cross = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": second_id, "run_id": run_id }),
    )
    .await
    .unwrap_err();
    assert!(
        cross.message.contains("unknown or expired run_id"),
        "{}",
        cross.message
    );
    destroy(&service, &second_id).await?;

    // S07/S08: suite ambiguity and outside project_dir are rejected.
    let p1 = token_dir("u3-suite-one");
    let p2 = token_dir("u3-suite-two");
    for dir in [p1.path(), p2.path()] {
        std::fs::create_dir_all(dir.join("tests"))?;
        std::fs::write(
            dir.join("tests/test_same.lua"),
            "local T = MiniTest.new_set()\nT['same'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
        )?;
    }
    let ambiguous_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                fixture("debug/plugins/mini-test-upstream"),
                p1.path().display().to_string(),
                p2.path().display().to_string()
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let ambiguous_id = ambiguous_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let ambiguous = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": ambiguous_id, "runner": "mini", "scope": "suite" }),
    )
    .await
    .unwrap_err();
    assert!(
        ambiguous.message.contains("ambiguous"),
        "{}",
        ambiguous.message
    );
    let outside_project = token_dir("u3-outside-project");
    std::fs::create_dir_all(outside_project.path().join("tests"))?;
    let outside_suite = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": ambiguous_id,
            "runner": "mini",
            "scope": "suite",
            "project_dir": outside_project.path().display().to_string()
        }),
    )
    .await
    .unwrap_err();
    assert!(
        outside_suite.message.contains("outside the experiment"),
        "{}",
        outside_suite.message
    );
    let explicit = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": ambiguous_id,
            "runner": "mini",
            "scope": "suite",
            "project_dir": p1.path().display().to_string()
        }),
    )
    .await?;
    assert_eq!(explicit["data"]["counts"]["pass"], json!(1), "{explicit}");
    destroy(&service, &ambiguous_id).await?;

    // S10: a symlink inside a plugin pointing outside is rejected.
    let link_project = token_dir("u3-link-project");
    std::fs::create_dir_all(link_project.path().join("tests"))?;
    std::fs::write(
        link_project.path().join("tests/test_ok.lua"),
        "local T = MiniTest.new_set()\nT['ok'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
    )?;
    std::os::unix::fs::symlink(&sentinel, link_project.path().join("tests/link.lua"))?;
    let link_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_source": "link",
            "plugin_dirs": [
                fixture("debug/plugins/mini-test-upstream"),
                link_project.path().display().to_string()
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let link_id = link_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let symlink_run = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": link_id, "file": "tests/link.lua" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        symlink_run.data.as_ref().and_then(|d| d.get("error_type")),
        Some(&json!("invalid_test_request")),
        "{symlink_run}"
    );
    assert_eq!(
        std::fs::read_to_string(&sentinel)?,
        "return { secret = true }\n"
    );
    destroy(&service, &link_id).await?;

    // S11: plugin directory with spaces and Chinese loads the exact file.
    let weird_root = token_dir("u3-weird-root");
    let weird = weird_root.path().join("plugin 中文");
    std::fs::create_dir_all(weird.join("tests"))?;
    std::fs::write(
        weird.join("tests/test_ok.lua"),
        "local T = MiniTest.new_set()\nT['ok'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
    )?;
    let weird_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                fixture("debug/plugins/mini-test-upstream"),
                weird.display().to_string()
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let weird_id = weird_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let weird_run = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": weird_id, "file": "tests/test_ok.lua" }),
    )
    .await?;
    assert_eq!(weird_run["data"]["counts"]["pass"], json!(1), "{weird_run}");
    destroy(&service, &weird_id).await?;

    // X11: an unwritable event path reports event_write_failed without
    // parsing stdout as a fallback.
    let init_dir = token_dir("u3-event-init");
    let init = init_dir.path().join("init.lua");
    std::fs::write(
        &init,
        "if vim.env.NVIM_MCP_MINI_EVENTS then vim.fn.mkdir(vim.env.NVIM_MCP_MINI_EVENTS, 'p') end\n",
    )?;
    let unwritable_exp = create(
        &service,
        json!({
            "mode": "custom",
            "config_path": init.display().to_string(),
            "plugin_dirs": [fixture("debug/plugins/mini-test-upstream")],
            "files": [pass_path.display().to_string()],
            "confirm_trusted": true
        }),
    )
    .await?;
    let unwritable_id = unwritable_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let unwritable = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": unwritable_id, "file": "pass_mini.lua" }),
    )
    .await?;
    assert_eq!(unwritable["data"]["status"], json!("error"), "{unwritable}");
    assert_eq!(
        unwritable["data"]["reason"],
        json!("event_write_failed"),
        "{unwritable}"
    );
    assert_eq!(unwritable["data"]["parsed"], json!(false), "{unwritable}");
    assert_eq!(unwritable["data"]["counts"]["error"], json!(1));
    destroy(&service, &unwritable_id).await?;

    // X12: an archive directory that cannot be created produces a warning
    // and no report_path.
    let archive_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/mini-test-upstream")],
            "files": [pass_path.display().to_string()],
            "confirm_trusted": true
        }),
    )
    .await?;
    let archive_id = archive_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let archive_root = archive_exp["data"]["private_root"].as_str().unwrap();
    std::fs::write(
        std::path::Path::new(archive_root).join("test-reports"),
        "block",
    )?;
    let archive = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": archive_id, "file": "pass_mini.lua" }),
    )
    .await?;
    assert_eq!(archive["data"]["status"], json!("passed"), "{archive}");
    assert_eq!(archive["data"]["report_path"], Value::Null, "{archive}");
    assert!(
        array(&archive["warnings"]).iter().any(|warning| warning
            .as_str()
            .is_some_and(|text| text.contains("cannot archive test report"))),
        "{archive}"
    );
    destroy(&service, &archive_id).await?;

    // X14: a cleanup failure reports the residual path and status.
    let residual_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/mini-test-upstream")],
            "confirm_trusted": true
        }),
    )
    .await?;
    let residual_id = residual_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let residual_root = residual_exp["data"]["private_root"]
        .as_str()
        .unwrap()
        .to_string();
    let locked = std::path::Path::new(&residual_root).join("work/locked");
    std::fs::create_dir_all(&locked)?;
    std::fs::write(locked.join("keep"), "x")?;
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&locked)?.permissions();
        permissions.set_mode(0o500);
        std::fs::set_permissions(&locked, permissions)?;
    }
    let destroyed = destroy(&service, &residual_id).await?;
    assert_eq!(
        destroyed["data"]["status"],
        json!("cleanup_failed"),
        "{destroyed}"
    );
    assert_eq!(
        destroyed["data"]["cleanup"]["directory_removed"],
        json!(false),
        "{destroyed}"
    );
    assert!(
        array(&destroyed["data"]["cleanup"]["notes"])
            .iter()
            .any(|note| note
                .as_str()
                .is_some_and(|text| text.contains(&residual_root))),
        "cleanup failure must name the residual path: {destroyed}"
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&locked)?.permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&locked, permissions)?;
    }
    std::fs::remove_dir_all(&residual_root)?;

    destroy(&service, &id).await?;
    // S19: after destroy the saved run id is no longer readable and does not
    // trigger a rerun.
    let expired = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "run_id": run_id }),
    )
    .await
    .unwrap_err();
    assert!(
        expired.message.contains("unknown experiment"),
        "{}",
        expired.message
    );

    // S18: no live experiment remains (the deliberately failed cleanup from
    // X14 stays listed as cleanup_failed with its residual identifier).
    let list = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    assert!(
        array(&list["data"]["experiments"])
            .iter()
            .all(|experiment| { experiment["status"].as_str() == Some("cleanup_failed") }),
        "{list}"
    );

    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U4: PickerDemo normal control (V01-V30)
// =============================================================================

async fn picker_create(
    service: &Mcp,
    cols: u16,
    rows: u16,
) -> Result<String, Box<dyn std::error::Error>> {
    let created = create(
        service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/picker-demo")],
            "ui_backend": "persistent",
            "cols": cols,
            "rows": rows,
            "confirm_trusted": true
        }),
    )
    .await?;
    assert_eq!(created["data"]["status"], json!("ready"), "{created}");
    Ok(created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string())
}

const PICKER_OBSERVE_LUA: &str = r#"
local p = require('picker')
local s = p.state()
local win = vim.api.nvim_get_current_win()
local buf = nil
local mark_row, mark_hl = nil, nil
local lines = {}
if vim.api.nvim_win_is_valid(win) and vim.bo[vim.api.nvim_win_get_buf(win)].filetype == 'picker' then
  buf = vim.api.nvim_win_get_buf(win)
  lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  local marks = vim.api.nvim_buf_get_extmarks(buf, -1, {0, 0}, {-1, -1}, {details = true})
  for _, m in ipairs(marks) do
    local d = m[4] or {}
    if d.hl_group == 'PickerDemoSelection' then
      mark_row = m[2]
      mark_hl = d.hl_group
    end
  end
end
return {
  open = s.open,
  mode = s.mode,
  query = s.query,
  selected = s.selected,
  filtered = s.filtered,
  lines = lines,
  mark_row = mark_row,
  mark_hl = mark_hl,
  chosen = _G.picker_selected or {},
  closed = _G.picker_closed or 0,
  current_win = win,
  errmsg = vim.v.errmsg,
}
"#;

fn picker_setup_lua(items_lua: &str) -> String {
    format!(
        r#"_G.picker_selected = {{}}
_G.picker_closed = 0
require('picker').setup({{
  items = {items_lua},
  on_select = function(item) table.insert(_G.picker_selected, item) end,
  on_close = function() _G.picker_closed = _G.picker_closed + 1 end,
}})
return true"#
    )
}

fn picker_observe_step() -> Value {
    json!({ "type": "lua", "code": PICKER_OBSERVE_LUA })
}

fn picker_wait_step(condition: &str) -> Value {
    json!({
        "type": "lua",
        "code": format!(
            "local ok = vim.wait(2000, function() local s = require('picker').state(); return {condition} end, 10); return ok"
        )
    })
}

fn picker_lua_returned(report: &Value, index: usize) -> Value {
    report["steps"][index]["result"]["returned"].clone()
}

#[tokio::test]
async fn test_u4_picker_v01_v18_ui_contract() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    // V01/V02/V07-V10: default window content, geometry, single float and
    // highlight movement with edge clamping.
    let id = picker_create(&service, 80, 24).await?;
    let report = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua("{'alpha','beta','中文','🙂'}") },
            { "type": "command", "command": "PickerOpen" },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerOpen" },
            { "type": "query", "probe": "floats" },
            { "type": "keys", "keys": "j", "mode": "input" },
            picker_observe_step(),
            { "type": "keys", "keys": "j", "mode": "input" },
            picker_observe_step(),
            { "type": "keys", "keys": "j", "mode": "input" },
            picker_observe_step(),
            { "type": "keys", "keys": "j", "mode": "input" },
            picker_observe_step(),
            { "type": "keys", "keys": "k", "mode": "input" },
            picker_observe_step(),
            { "type": "keys", "keys": "k", "mode": "input" },
            picker_observe_step(),
            { "type": "keys", "keys": "k", "mode": "input" },
            picker_observe_step(),
            { "type": "keys", "keys": "k", "mode": "input" },
            picker_observe_step(),
        ]),
    )
    .await?;
    assert_eq!(report["data"]["run"]["completed"], json!(true), "{report}");
    let floats1 = &report["data"]["run"]["steps"][2]["result"];
    assert_eq!(floats1["count"], json!(1), "{floats1}");
    let float1 = &floats1["floats"][0];
    assert!(
        float1["border"]
            .as_array()
            .is_some_and(|border| border.len() == 8
                && border
                    .iter()
                    .all(|cell| cell.as_str().is_some_and(|text| !text.is_empty()))),
        "expected resolved single border: {float1}"
    );
    assert_eq!(float1["relative"], json!("editor"), "{float1}");
    assert_eq!(
        float1["lines"],
        json!(["alpha", "beta", "中文", "🙂"]),
        "{float1}"
    );
    assert!(float1["screen"]["outer_row"].as_i64().unwrap() >= 0);
    assert!(float1["screen"]["outer_col"].as_i64().unwrap() >= 0);
    assert!(
        float1["screen"]["outer_row"].as_i64().unwrap()
            + float1["screen"]["outer_height"].as_i64().unwrap()
            <= 24,
        "{float1}"
    );
    assert!(
        float1["screen"]["outer_col"].as_i64().unwrap()
            + float1["screen"]["outer_width"].as_i64().unwrap()
            <= 80,
        "{float1}"
    );
    let observe1 = picker_lua_returned(&report["data"]["run"], 3);
    assert_eq!(observe1["mark_row"], json!(0), "{observe1}");
    assert_eq!(
        observe1["mark_hl"],
        json!("PickerDemoSelection"),
        "{observe1}"
    );
    assert_eq!(observe1["selected"], json!(1), "{observe1}");
    assert_eq!(observe1["lines"], json!(["alpha", "beta", "中文", "🙂"]));
    let floats2 = &report["data"]["run"]["steps"][5]["result"];
    assert_eq!(
        floats2["count"],
        json!(1),
        "re-open must keep one float: {floats2}"
    );
    assert_eq!(floats2["floats"][0]["win"], float1["win"]);
    let expected_selected = [(7usize, 2i64, 1i64), (9, 3, 2), (11, 4, 3), (13, 4, 3)];
    for (step, selected, row) in expected_selected {
        let observe = picker_lua_returned(&report["data"]["run"], step);
        assert_eq!(observe["selected"], json!(selected), "{observe}");
        assert_eq!(observe["mark_row"], json!(row), "{observe}");
        assert_eq!(
            observe["lines"][row as usize].as_str(),
            observe["filtered"][selected as usize - 1].as_str(),
            "{observe}"
        );
    }
    let expected_back = [(15usize, 3i64, 2i64), (17, 2, 1), (19, 1, 0), (21, 1, 0)];
    for (step, selected, row) in expected_back {
        let observe = picker_lua_returned(&report["data"]["run"], step);
        assert_eq!(observe["selected"], json!(selected), "{observe}");
        assert_eq!(observe["mark_row"], json!(row), "{observe}");
    }
    destroy(&service, &id).await?;

    // V03/V04/V05: q and Esc close, PickerClose twice is silent.
    let id = picker_create(&service, 80, 24).await?;
    let closed = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua("{'alpha','beta','中文','🙂'}") },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "q", "mode": "input" },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "<Esc>", "mode": "input" },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
            { "type": "command", "command": "PickerClose" },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
        ]),
    )
    .await?;
    assert_eq!(closed["data"]["run"]["completed"], json!(true), "{closed}");
    assert_eq!(
        closed["data"]["run"]["steps"][3]["result"]["count"],
        json!(0)
    );
    let after_q = picker_lua_returned(&closed["data"]["run"], 4);
    assert_eq!(after_q["closed"], json!(1), "{after_q}");
    assert_eq!(
        closed["data"]["run"]["steps"][7]["result"]["count"],
        json!(0)
    );
    let after_esc = picker_lua_returned(&closed["data"]["run"], 8);
    assert_eq!(after_esc["closed"], json!(2), "{after_esc}");
    assert_eq!(
        closed["data"]["run"]["steps"][11]["result"]["count"],
        json!(0)
    );
    let after_twice = picker_lua_returned(&closed["data"]["run"], 12);
    assert_eq!(after_twice["errmsg"], json!(""), "{after_twice}");
    assert_eq!(after_twice["closed"], json!(2), "{after_twice}");
    destroy(&service, &id).await?;

    // V12/V13/V14/V18/V17: filter, empty state, clear restores items, Esc
    // returns to list mode, q is a query character while filtering.
    let id = picker_create(&service, 80, 24).await?;
    let filter = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua("{'alpha','beta','中文','🙂'}") },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "/", "mode": "input" },
            { "type": "keys", "keys": "beta", "mode": "input" },
            picker_wait_step("s.query == 'beta' and #s.filtered == 1"),
            picker_observe_step(),
            { "type": "keys", "keys": "<CR>", "mode": "input" },
            picker_observe_step(),
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "/", "mode": "input" },
            { "type": "keys", "keys": "zzz", "mode": "input" },
            picker_wait_step("s.query == 'zzz' and #s.filtered == 0"),
            picker_observe_step(),
            { "type": "keys", "keys": "<BS><BS><BS>", "mode": "input" },
            picker_wait_step("s.query == '' and #s.filtered == 4"),
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "/", "mode": "input" },
            { "type": "keys", "keys": "beta", "mode": "input" },
            picker_wait_step("s.query == 'beta' and #s.filtered == 1"),
            { "type": "keys", "keys": "<Esc>", "mode": "input" },
            picker_wait_step("s.mode == 'list'"),
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "/", "mode": "input" },
            { "type": "keys", "keys": "q", "mode": "input" },
            picker_wait_step("s.query == 'q'"),
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
        ]),
    )
    .await?;
    assert_eq!(filter["data"]["run"]["completed"], json!(true), "{filter}");
    let filtering = picker_lua_returned(&filter["data"]["run"], 5);
    assert_eq!(filtering["mode"], json!("filter"), "{filtering}");
    assert_eq!(filtering["query"], json!("beta"), "{filtering}");
    assert_eq!(filtering["filtered"], json!(["beta"]), "{filtering}");
    assert_eq!(filtering["lines"], json!(["beta", "beta"]), "{filtering}");
    assert_eq!(filtering["mark_row"], json!(1), "{filtering}");
    let chosen = picker_lua_returned(&filter["data"]["run"], 7);
    assert_eq!(chosen["chosen"], json!(["beta"]), "{chosen}");
    assert_eq!(chosen["open"], json!(false), "{chosen}");
    let empty = picker_lua_returned(&filter["data"]["run"], 12);
    assert_eq!(empty["lines"], json!(["zzz", "No matches"]), "{empty}");
    assert_eq!(empty["selected"], json!(0), "{empty}");
    assert_eq!(empty["mark_row"], Value::Null, "{empty}");
    let restored = picker_lua_returned(&filter["data"]["run"], 15);
    assert_eq!(
        restored["lines"],
        json!(["", "alpha", "beta", "中文", "🙂"]),
        "{restored}"
    );
    assert_eq!(restored["selected"], json!(1), "{restored}");
    assert_eq!(restored["filtered"], json!(["alpha", "beta", "中文", "🙂"]));
    let escaped = picker_lua_returned(&filter["data"]["run"], 24);
    assert_eq!(
        filter["data"]["run"]["steps"][23]["result"]["count"],
        json!(1)
    );
    assert_eq!(escaped["mode"], json!("list"), "{escaped}");
    assert_eq!(escaped["query"], json!("beta"), "{escaped}");
    assert_eq!(escaped["lines"], json!(["beta"]), "{escaped}");
    assert_eq!(escaped["mark_row"], json!(0), "{escaped}");
    let q_in_filter = picker_lua_returned(&filter["data"]["run"], 31);
    assert_eq!(
        filter["data"]["run"]["steps"][30]["result"]["count"],
        json!(1)
    );
    assert_eq!(q_in_filter["query"], json!("q"), "{q_in_filter}");
    assert_eq!(
        q_in_filter["lines"],
        json!(["q", "No matches"]),
        "{q_in_filter}"
    );
    destroy(&service, &id).await?;

    // V11: empty dataset shows No matches and Enter does not submit.
    let id = picker_create(&service, 80, 24).await?;
    let empty = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua("{}") },
            { "type": "command", "command": "PickerOpen" },
            { "type": "query", "probe": "floats" },
            { "type": "keys", "keys": "<CR>", "mode": "input" },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
        ]),
    )
    .await?;
    assert_eq!(empty["data"]["run"]["completed"], json!(true), "{empty}");
    assert_eq!(
        empty["data"]["run"]["steps"][2]["result"]["floats"][0]["lines"],
        json!(["No matches"])
    );
    assert_eq!(
        empty["data"]["run"]["steps"][4]["result"]["count"],
        json!(1)
    );
    let empty_obs = picker_lua_returned(&empty["data"]["run"], 5);
    assert_eq!(empty_obs["chosen"], json!([]), "{empty_obs}");
    assert_eq!(empty_obs["selected"], json!(0));
    destroy(&service, &id).await?;

    // V15/V16: Chinese rendering and Emoji round trip.
    let id = picker_create(&service, 80, 24).await?;
    let special = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua("{'alpha','beta','中文','🙂'}") },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "/", "mode": "input" },
            { "type": "keys", "keys": "中文", "mode": "input" },
            picker_wait_step("s.query == '中文' and #s.filtered == 1"),
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "/", "mode": "input" },
            { "type": "keys", "keys": "🙂", "mode": "input" },
            picker_wait_step("s.query == '🙂' and #s.filtered == 1"),
            { "type": "keys", "keys": "<CR>", "mode": "input" },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
        ]),
    )
    .await?;
    assert_eq!(
        special["data"]["run"]["completed"],
        json!(true),
        "{special}"
    );
    let chinese_float = &special["data"]["run"]["steps"][5]["result"]["floats"][0];
    assert_eq!(
        chinese_float["lines"],
        json!(["中文", "中文"]),
        "{chinese_float}"
    );
    assert!(
        chinese_float["border"]
            .as_array()
            .is_some_and(|border| border.len() == 8
                && border
                    .iter()
                    .all(|cell| cell.as_str().is_some_and(|text| !text.is_empty()))),
        "expected resolved single border: {chinese_float}"
    );
    assert!(chinese_float["screen"]["outer_width"].as_i64().unwrap() >= 6);
    let chinese_obs = picker_lua_returned(&special["data"]["run"], 6);
    assert_eq!(chinese_obs["lines"], json!(["中文", "中文"]));
    assert_eq!(chinese_obs["mark_row"], json!(1));
    assert_eq!(
        special["data"]["run"]["steps"][13]["result"]["count"],
        json!(0)
    );
    let emoji_obs = picker_lua_returned(&special["data"]["run"], 14);
    assert_eq!(emoji_obs["chosen"], json!(["🙂"]), "{emoji_obs}");
    destroy(&service, &id).await?;

    // V06: closing returns focus to the original right-hand split.
    let id = picker_create(&service, 80, 24).await?;
    let focus = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua("{'alpha','beta','中文','🙂'}") },
            { "type": "lua", "code": "vim.cmd('vsplit'); vim.g.picker_right_win = vim.api.nvim_get_current_win(); return vim.g.picker_right_win" },
            { "type": "command", "command": "PickerOpen" },
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
            { "type": "lua", "code": "return { current = vim.api.nvim_get_current_win(), right = vim.g.picker_right_win }" },
            { "type": "query", "probe": "floats" },
        ]),
    )
    .await?;
    assert_eq!(focus["data"]["run"]["completed"], json!(true), "{focus}");
    let after_focus = picker_lua_returned(&focus["data"]["run"], 5);
    assert_eq!(
        after_focus["current"], after_focus["right"],
        "{after_focus}"
    );
    assert_eq!(
        focus["data"]["run"]["steps"][6]["result"]["count"],
        json!(0)
    );
    destroy(&service, &id).await?;

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn test_u4_picker_v19_v30_async_resize_lifecycle() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;

    // V19/V20: out-of-order async fetch keeps the latest query; a pending
    // callback after close is ignored without errors.
    let id = picker_create(&service, 80, 24).await?;
    let async_run = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": r#"_G.picker_selected = {}
_G.picker_closed = 0
_G.picker_pending = {}
require('picker').setup({
  items = {'alpha','beta','中文','🙂'},
  on_select = function(item) table.insert(_G.picker_selected, item) end,
  on_close = function() _G.picker_closed = _G.picker_closed + 1 end,
  fetch = function(query, cb) table.insert(_G.picker_pending, { query = query, cb = cb }) end,
})
return true"# },
            { "type": "command", "command": "PickerOpen" },
            { "type": "lua", "code": "local p = require('picker'); p.set_query('alpha'); p.set_query('beta'); return #_G.picker_pending" },
            { "type": "lua", "code": r#"local beta_cb, alpha_cb
for _, entry in ipairs(_G.picker_pending) do
  if entry.query == 'beta' then beta_cb = entry.cb
  elseif entry.query == 'alpha' then alpha_cb = entry.cb end
end
beta_cb({ 'beta' })
vim.wait(300, function() local s = require('picker').state(); return #s.filtered == 1 and s.filtered[1] == 'beta' end)
alpha_cb({ 'alpha' })
vim.wait(100, function() return true end)
local s = require('picker').state()
return { pending = #_G.picker_pending, filtered = s.filtered, selected = s.selected, query = s.query, open = s.open }"# },
            { "type": "lua", "code": r#"local p = require('picker')
p.set_query('gamma')
local entry = _G.picker_pending[#_G.picker_pending]
p.close()
entry.cb({ 'gamma' })
vim.wait(100, function() return true end)
local s = p.state()
return { query = entry.query, open = s.open, filtered = s.filtered, errmsg = vim.v.errmsg, closed = _G.picker_closed }"# },
            { "type": "query", "probe": "floats" },
        ]),
    )
    .await?;
    assert_eq!(
        async_run["data"]["run"]["completed"],
        json!(true),
        "{async_run}"
    );
    let pending_count = picker_lua_returned(&async_run["data"]["run"], 2);
    assert_eq!(pending_count, json!(2), "{pending_count}");
    let async_obs = picker_lua_returned(&async_run["data"]["run"], 3);
    assert_eq!(async_obs["filtered"], json!(["beta"]), "{async_obs}");
    assert_eq!(async_obs["selected"], json!(1), "{async_obs}");
    assert_eq!(async_obs["query"], json!("beta"), "{async_obs}");
    assert_eq!(async_obs["open"], json!(true), "{async_obs}");
    let late_obs = picker_lua_returned(&async_run["data"]["run"], 4);
    assert_eq!(late_obs["query"], json!("gamma"), "{late_obs}");
    assert_eq!(late_obs["open"], json!(false), "{late_obs}");
    assert_eq!(late_obs["filtered"], json!([]), "{late_obs}");
    assert_eq!(late_obs["errmsg"], json!(""), "{late_obs}");
    assert_eq!(
        async_run["data"]["run"]["steps"][5]["result"]["count"],
        json!(0)
    );
    destroy(&service, &id).await?;

    // V22/V23: resizing keeps the border inside 32x10 and preserves filter
    // query and selection through shrink and restore.
    let id = picker_create(&service, 80, 24).await?;
    let lua_geometric_fit = |cols: u32, rows: u32| -> String {
        format!(
            r#"local ok = vim.wait(2000, function()
  local win = nil
  for _, id in ipairs(vim.api.nvim_list_wins()) do
    local ok_buf, buf = pcall(vim.api.nvim_win_get_buf, id)
    if ok_buf and vim.api.nvim_buf_is_valid(buf) and vim.bo[buf].filetype == 'picker' then win = id end
  end
  if not win then return false end
  local cfg = vim.api.nvim_win_get_config(win)
  local pos = vim.api.nvim_win_get_position(win)
  return pos[1] >= 0 and pos[2] >= 0
    and pos[1] + (cfg.height or 0) + 2 <= {rows}
    and pos[2] + (cfg.width or 0) + 2 <= {cols}
end)
return ok"#
        )
    };
    let resize_run = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua("{'alpha','beta','中文','🙂'}") },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "/", "mode": "input" },
            { "type": "keys", "keys": "a", "mode": "input" },
            picker_wait_step("s.query == 'a' and #s.filtered == 2"),
            { "type": "resize", "width": 32, "height": 10 },
            { "type": "lua", "code": lua_geometric_fit(32, 10) },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "resize", "width": 80, "height": 24 },
            { "type": "lua", "code": lua_geometric_fit(80, 24) },
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
            { "type": "command", "command": "PickerClose" },
        ]),
    )
    .await?;
    assert_eq!(
        resize_run["data"]["run"]["completed"],
        json!(true),
        "{resize_run}"
    );
    assert_eq!(
        picker_lua_returned(&resize_run["data"]["run"], 6),
        json!(true),
        "window must fit 32x10: {resize_run}"
    );
    let narrow = &resize_run["data"]["run"]["steps"][7]["result"]["floats"][0];
    assert!(narrow["screen"]["outer_row"].as_i64().unwrap() >= 0);
    assert!(narrow["screen"]["outer_col"].as_i64().unwrap() >= 0);
    assert!(
        narrow["screen"]["outer_row"].as_i64().unwrap()
            + narrow["screen"]["outer_height"].as_i64().unwrap()
            <= 10,
        "{narrow}"
    );
    assert!(
        narrow["screen"]["outer_col"].as_i64().unwrap()
            + narrow["screen"]["outer_width"].as_i64().unwrap()
            <= 32,
        "{narrow}"
    );
    let narrow_obs = picker_lua_returned(&resize_run["data"]["run"], 8);
    assert_eq!(narrow_obs["query"], json!("a"), "{narrow_obs}");
    assert_eq!(narrow_obs["selected"], json!(1), "{narrow_obs}");
    assert_eq!(
        narrow_obs["filtered"],
        json!(["alpha", "beta"]),
        "{narrow_obs}"
    );
    assert_eq!(
        picker_lua_returned(&resize_run["data"]["run"], 10),
        json!(true),
        "window must fit 80x24 again: {resize_run}"
    );
    let big_obs = picker_lua_returned(&resize_run["data"]["run"], 12);
    assert_eq!(big_obs["query"], json!("a"), "{big_obs}");
    assert_eq!(big_obs["selected"], json!(1), "{big_obs}");
    assert_eq!(big_obs["filtered"], json!(["alpha", "beta"]), "{big_obs}");
    destroy(&service, &id).await?;

    // V24: a hundred-item list scrolls so the 90th selection stays visible
    // and keeps its index.
    let items: Vec<String> = (1..=100)
        .map(|index| format!("'item-{index:03}'"))
        .collect();
    let items_lua = format!("{{{}}}", items.join(","));
    let id = picker_create(&service, 80, 24).await?;
    let many = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": picker_setup_lua(&items_lua) },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "j".repeat(89), "mode": "input" },
            picker_wait_step("s.selected == 90"),
            { "type": "query", "probe": "floats" },
            picker_observe_step(),
        ]),
    )
    .await?;
    assert_eq!(many["data"]["run"]["completed"], json!(true), "{many}");
    let many_obs = picker_lua_returned(&many["data"]["run"], 5);
    assert_eq!(many_obs["selected"], json!(90), "{many_obs}");
    let lines = array(&many_obs["lines"]);
    assert!(lines.len() <= 8, "window view is bounded: {many_obs}");
    assert!(
        lines.iter().all(|line| line.as_str() != Some("item-001")),
        "scrolled past the start: {many_obs}"
    );
    assert_eq!(
        lines.as_slice()[many_obs["mark_row"].as_u64().unwrap() as usize],
        json!("item-090"),
        "{many_obs}"
    );
    let many_float = &many["data"]["run"]["steps"][4]["result"]["floats"][0];
    assert!(
        many_float["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line == "item-090"),
        "{many_float}"
    );
    destroy(&service, &id).await?;

    // V25-V30: lifecycle leaves no buffers/autocmds, preserves host mapping,
    // other namespace marks and unrelated floats, and selects once.
    let id = picker_create(&service, 80, 24).await?;
    let lifecycle = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": r#"_G.picker_selected = {}
_G.picker_closed = 0
require('picker').setup({
  items = {'alpha','beta','中文','🙂'},
  on_select = function(item) table.insert(_G.picker_selected, item) end,
  on_close = function() _G.picker_closed = _G.picker_closed + 1 end,
})
vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'HOST', 'TEXT' })
vim.keymap.set('n', 'q', '<cmd>let g:host_q = 1<CR>', { buffer = 0 })
_G.other_ns = vim.api.nvim_create_namespace('OtherNs')
vim.api.nvim_buf_set_extmark(0, _G.other_ns, 0, 0, { end_row = 0, end_col = 4 })
local obuf = vim.api.nvim_create_buf(false, true)
vim.api.nvim_buf_set_lines(obuf, 0, -1, false, { 'OTHER FLOAT' })
_G.other_win = vim.api.nvim_open_win(obuf, false, {
  relative = 'editor', anchor = 'NW', row = 0, col = 60, width = 12, height = 1, border = 'single'
})
_G.baseline_buffers = #vim.api.nvim_list_bufs()
local ok_group, group_events = pcall(vim.api.nvim_get_autocmds, { group = 'PickerDemo' })
_G.baseline_autocmds = ok_group and #group_events or 0
_G.baseline_mapping = vim.fn.maparg('q', 'n', false, true).rhs
return { buffers = _G.baseline_buffers, autocmds = _G.baseline_autocmds, mapping = _G.baseline_mapping }"# },
            { "type": "lua", "code": r#"for _ = 1, 10 do
  vim.cmd('PickerOpen')
  vim.cmd('PickerClose')
end
local marks = vim.api.nvim_buf_get_extmarks(0, _G.other_ns, {0, 0}, {-1, -1}, {details = false})
local other_valid = vim.api.nvim_win_is_valid(_G.other_win)
local other_lines = {}
if other_valid then
  other_lines = vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(_G.other_win), 0, -1, false)
end
local ok_group, group_events = pcall(vim.api.nvim_get_autocmds, { group = 'PickerDemo' })
return {
  buffers = #vim.api.nvim_list_bufs(),
  autocmds = ok_group and #group_events or 0,
  mapping = vim.fn.maparg('q', 'n', false, true).rhs,
  marks = #marks,
  other_valid = other_valid,
  other_lines = other_lines,
  closed = _G.picker_closed,
}"# },
            { "type": "command", "command": "PickerOpen" },
            { "type": "keys", "keys": "j", "mode": "input" },
            { "type": "keys", "keys": "<CR>", "mode": "input" },
            { "type": "lua", "code": r#"local marks = vim.api.nvim_buf_get_extmarks(0, _G.other_ns, {0, 0}, {-1, -1}, {details = false})
local other_valid = vim.api.nvim_win_is_valid(_G.other_win)
local other_lines = {}
if other_valid then
  other_lines = vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(_G.other_win), 0, -1, false)
end
return {
  chosen = _G.picker_selected,
  marks = #marks,
  other_valid = other_valid,
  other_lines = other_lines,
  closed = _G.picker_closed,
  mapping = vim.fn.maparg('q', 'n', false, true).rhs,
}"# },
            { "type": "query", "probe": "floats" },
        ]),
    )
    .await?;
    assert_eq!(
        lifecycle["data"]["run"]["completed"],
        json!(true),
        "{lifecycle}"
    );
    let baseline = picker_lua_returned(&lifecycle["data"]["run"], 0);
    let after_loops = picker_lua_returned(&lifecycle["data"]["run"], 1);
    assert_eq!(after_loops["buffers"], baseline["buffers"], "{after_loops}");
    assert_eq!(
        after_loops["autocmds"], baseline["autocmds"],
        "{after_loops}"
    );
    assert_eq!(after_loops["mapping"], baseline["mapping"], "{after_loops}");
    assert_eq!(after_loops["marks"], json!(1), "{after_loops}");
    assert_eq!(after_loops["other_valid"], json!(true), "{after_loops}");
    assert_eq!(after_loops["other_lines"], json!(["OTHER FLOAT"]));
    assert_eq!(after_loops["closed"], json!(10), "{after_loops}");
    let selected_once = picker_lua_returned(&lifecycle["data"]["run"], 5);
    assert_eq!(selected_once["chosen"], json!(["beta"]), "{selected_once}");
    assert_eq!(selected_once["closed"], json!(11), "{selected_once}");
    assert_eq!(selected_once["marks"], json!(1), "{selected_once}");
    assert_eq!(selected_once["other_valid"], json!(true), "{selected_once}");
    assert_eq!(selected_once["other_lines"], json!(["OTHER FLOAT"]));
    assert_eq!(selected_once["mapping"], baseline["mapping"]);
    let remaining_floats = &lifecycle["data"]["run"]["steps"][6]["result"];
    assert_eq!(remaining_floats["count"], json!(1), "{remaining_floats}");
    assert_eq!(
        remaining_floats["floats"][0]["lines"],
        json!(["OTHER FLOAT"]),
        "{remaining_floats}"
    );
    destroy(&service, &id).await?;

    service.cancel().await?;
    Ok(())
}

// =============================================================================
// U5: portable regression templates (G01-G25)
// =============================================================================

fn write_template_project(
    root: &std::path::Path,
    insert_bug: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let templates =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/nvim-plugin-dev/templates");
    std::fs::create_dir_all(root.join("tests"))?;
    std::fs::create_dir_all(root.join("plugin"))?;
    std::fs::create_dir_all(root.join("lua/sample"))?;
    std::fs::copy(
        templates.join("minimal_init.lua"),
        root.join("tests/minimal_init.lua"),
    )?;
    std::fs::write(
        root.join("plugin/sample.lua"),
        r#"if vim.g.loaded_sample then return end
vim.g.loaded_sample = true
vim.api.nvim_create_user_command('SampleInsert', function(opts)
  require('sample').insert(opts.args)
end, { nargs = '*' })
"#,
    )?;
    let insert = if insert_bug { "text:sub(2)" } else { "text" };
    std::fs::write(
        root.join("lua/sample/init.lua"),
        format!(
            "local M = {{}}\nfunction M.insert(text)\n  local value = {insert}\n  vim.api.nvim_buf_set_lines(0, 0, -1, false, {{ value }})\nend\nreturn M\n"
        ),
    )?;
    let template = std::fs::read_to_string(templates.join("test_plugin.lua"))?;
    let body = r#"  child.lua([==[vim.api.nvim_cmd({ cmd = 'SampleInsert', args = { [[中文 "引号" \ backslash]] } }, {})]==])
  local lines = child.api.nvim_buf_get_lines(0, 0, -1, false)
  MiniTest.expect.equality(lines, { [[中文 "引号" \ backslash]] })"#;
    let placeholder = "  -- @PROJECT_TEST_BODY@\n  error('replace @PROJECT_TEST_BODY@ before running this template')";
    let instantiated = template.replace(placeholder, body);
    assert!(instantiated.contains("SampleInsert"));
    std::fs::write(root.join("tests/test_regression.lua"), instantiated)?;
    Ok(())
}

#[tokio::test]
async fn test_u5_templates_reproduce_old_failure_and_fixed_pass() -> TestResult {
    let _serial = serial();
    let old_dir = token_dir("u5-old");
    let fixed_dir = token_dir("u5-fixed");
    write_template_project(old_dir.path(), true)?;
    write_template_project(fixed_dir.path(), false)?;
    let deps = fixture("debug/plugins/mini-test-upstream");
    let run = |root: &std::path::Path| -> std::process::Output {
        let lua = "lua local ok, err = pcall(function() require('mini.test').run_file('tests/test_regression.lua') end); if not ok then io.stderr:write(tostring(err) .. '\\n'); vim.cmd('cquit 2') end";
        std::process::Command::new(super::sandbox::NVIM_BIN)
            .args(["--headless", "-n", "-i", "NONE", "-u"])
            .arg(root.join("tests/minimal_init.lua"))
            .arg("-c")
            .arg(lua)
            .current_dir(root)
            .env("NVIM_PLUGIN_DEPS", &deps)
            .env_remove("NVIM")
            .env_remove("NVIM_LISTEN_ADDRESS")
            .env_remove("NVIM_APPNAME")
            .output()
            .expect("run template project")
    };
    let old = run(old_dir.path());
    let old_text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&old.stdout),
        String::from_utf8_lossy(&old.stderr)
    );
    assert!(!old.status.success(), "old tree must fail: {old_text}");
    assert!(
        old_text.contains("Fails (1)") && old_text.contains("project regression"),
        "old failure must come from the target assertion: {old_text}"
    );
    let fixed = run(fixed_dir.path());
    let fixed_text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&fixed.stdout),
        String::from_utf8_lossy(&fixed.stderr)
    );
    assert!(fixed.status.success(), "fixed tree must pass: {fixed_text}");
    assert!(fixed_text.contains("Fails (0)"), "{fixed_text}");
    assert!(
        fixed_text.contains("Total number of cases:"),
        "{fixed_text}"
    );
    Ok(())
}

// =============================================================================
// U7 adversarial checks: skip scope, selection ambiguity, runner source,
// read-only identifiers and verdict conflicts.
// =============================================================================

#[tokio::test]
async fn test_adversarial_skip_scope_selection_and_verdicts() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let project = token_dir("adv-project");
    let tests = project.path().join("tests");
    std::fs::create_dir_all(&tests)?;
    std::fs::write(
        tests.join("test_skip_scope.lua"),
        r#"local T = MiniTest.new_set()
local PostCase = MiniTest.new_set({ hooks = { post_case = function() MiniTest.skip('ignored post case') end } })
PostCase['post case skip ignored'] = function() end
T['post_case'] = PostCase
local PreOnce = MiniTest.new_set({ hooks = { pre_once = function() MiniTest.skip('ignored pre once') end } })
PreOnce['pre once skip ignored'] = function() end
T['pre_once'] = PreOnce
local PostOnce = MiniTest.new_set({ hooks = { post_once = function() MiniTest.skip('ignored post once') end } })
PostOnce['post once skip ignored'] = function() end
T['post_once'] = PostOnce
return T
"#,
    )?;
    let lua_script = token_dir("adv-script");
    let lua_file = lua_script.path().join("fail_zero_exit.lua");
    std::fs::write(
        &lua_file,
        "print(vim.json.encode({ pass = 0, fail = 1, failures = { { name = 'lua fail', output = 'boom' } } }))\n",
    )?;
    let created = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                fixture("debug/plugins/mini-test-upstream"),
                project.path().display().to_string()
            ],
            "files": [lua_file],
            "confirm_trusted": true
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Skip calls in pre_once/post_case/post_once are swallowed upstream and
    // must not be counted as skips by the wrapper.
    let skip_scope = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "file": "tests/test_skip_scope.lua" }),
    )
    .await?;
    assert_eq!(
        skip_scope["data"]["counts"]["pass"],
        json!(3),
        "{skip_scope}"
    );
    assert_eq!(
        skip_scope["data"]["counts"]["skip"],
        json!(0),
        "{skip_scope}"
    );
    assert_eq!(
        skip_scope["data"]["status"],
        json!("passed"),
        "{skip_scope}"
    );

    // Relative project_dir matching two plugin roots is ambiguous.
    let p1 = token_dir("adv-suite-one");
    let p2 = token_dir("adv-suite-two");
    for dir in [p1.path(), p2.path()] {
        std::fs::create_dir_all(dir.join("tests"))?;
        std::fs::write(
            dir.join("tests/test_same.lua"),
            "local T = MiniTest.new_set()\nT['same'] = function() MiniTest.expect.equality(1, 1) end\nreturn T\n",
        )?;
    }
    let ambiguous_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                fixture("debug/plugins/mini-test-upstream"),
                p1.path().display().to_string(),
                p2.path().display().to_string()
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let ambiguous_id = ambiguous_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let ambiguous = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": ambiguous_id,
            "runner": "mini",
            "scope": "suite",
            "project_dir": "tests"
        }),
    )
    .await
    .unwrap_err();
    assert!(
        ambiguous.message.contains("ambiguous"),
        "{}",
        ambiguous.message
    );
    assert_eq!(
        ambiguous
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("invalid_test_request")),
        "{ambiguous}"
    );

    // A tampered mini.test higher on runtimepath is rejected by source check.
    let tampered = token_dir("adv-tampered");
    std::fs::create_dir_all(tampered.path().join("lua/mini"))?;
    let upstream = std::fs::read_to_string(
        std::path::Path::new(&fixture("debug/plugins/mini-test-upstream"))
            .join("lua/mini/test.lua"),
    )?;
    std::fs::write(
        tampered.path().join("lua/mini/test.lua"),
        format!("{upstream}\n-- tampered\n"),
    )?;
    let tampered_exp = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                tampered.path().display().to_string(),
                fixture("debug/plugins/mini-test-upstream")
            ],
            "files": [fixture("debug/tests/test_real_mini.lua")],
            "confirm_trusted": true
        }),
    )
    .await?;
    let tampered_id = tampered_exp["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let tampered_run = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": tampered_id,
            "runner": "mini",
            "file": "test_real_mini.lua"
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        tampered_run
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("runner_invalid")),
        "{tampered_run}"
    );

    // Read-only run_id validation rejects path-like ids and mixed selectors.
    let injected = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": id, "run_id": "../escape" }),
    )
    .await
    .unwrap_err();
    assert!(
        injected.message.contains("invalid run_id"),
        "{}",
        injected.message
    );
    let mixed = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "run_id": "run-123-0001",
            "file": "tests/test_skip_scope.lua"
        }),
    )
    .await
    .unwrap_err();
    assert!(mixed.message.contains("read-only"), "{}", mixed.message);

    // Lua summary with failures and exit code zero records the conflict.
    let lua_conflict = call(
        &service,
        "debug_run_tests",
        json!({
            "experiment_id": id,
            "runner": "lua",
            "file": "fail_zero_exit.lua"
        }),
    )
    .await?;
    assert_eq!(
        lua_conflict["data"]["exit_code"],
        json!(0),
        "{lua_conflict}"
    );
    assert_eq!(lua_conflict["data"]["counts"]["fail"], json!(1));
    assert_eq!(lua_conflict["data"]["status"], json!("failed"));
    assert_eq!(
        lua_conflict["data"]["exit_code_conflict"],
        json!(true),
        "{lua_conflict}"
    );

    destroy(&service, &id).await?;
    destroy(&service, &ambiguous_id).await?;
    destroy(&service, &tampered_id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// P2 U5: trusted mini.test versions, verification and rejection paths
// =============================================================================

fn p2_u5_project() -> std::result::Result<(tempfile::TempDir, String), Box<dyn std::error::Error>> {
    let project = token_dir("p2-u5-project");
    let root = project.path();
    let tests = root.join("tests");
    std::fs::create_dir_all(&tests)?;
    std::fs::write(
        tests.join("test_pass.lua"),
        r#"local T = MiniTest.new_set()
T['alpha passes'] = function()
  MiniTest.expect.equality(1, 1)
end
T['beta passes'] = function()
  MiniTest.expect.equality(2, 2)
end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_fail.lua"),
        r#"local T = MiniTest.new_set()
T['fail one'] = function()
  MiniTest.expect.equality(1, 2)
end
T['fail two'] = function()
  error('second boom')
end
return T
"#,
    )?;
    std::fs::write(
        tests.join("test_select.lua"),
        r#"local T = MiniTest.new_set()
T['first case'] = function()
  MiniTest.expect.equality(1, 1)
end
T['second case'] = function()
  MiniTest.expect.equality(2, 2)
end
return T
"#,
    )?;
    let path = project.path().display().to_string();
    Ok((project, path))
}

fn p2_u5_failing_plugin_dir(
    name: &str,
    trusted: &std::path::Path,
    mutate: impl FnOnce(&[u8]) -> Vec<u8>,
) -> std::result::Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let dir = token_dir(name);
    std::fs::create_dir_all(dir.path().join("lua/mini"))?;
    let bytes = std::fs::read(trusted.join("lua/mini/test.lua"))?;
    std::fs::write(dir.path().join("lua/mini/test.lua"), mutate(&bytes))?;
    Ok(dir)
}

#[tokio::test]
async fn test_p2_u5_trusted_mini_versions_run_suites_and_selection() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let (_project, project_path) = p2_u5_project()?;

    for (fixture_name, version) in [
        ("debug/plugins/mini-test-upstream", "4038466"),
        ("debug/plugins/mini-test-v018", "v0.18.0"),
    ] {
        let created = create(
            &service,
            json!({
                "mode": "custom",
                "plugin_dirs": [fixture(fixture_name), project_path],
                "confirm_trusted": true
            }),
        )
        .await?;
        let id = created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();

        // Normal file selection reports a complete passing run with exit 0.
        let passing = call(
            &service,
            "debug_run_tests",
            json!({ "experiment_id": id, "runner": "mini", "file": "tests/test_pass.lua" }),
        )
        .await?;
        assert_eq!(
            passing["data"]["complete"],
            json!(true),
            "{version}: {passing}"
        );
        assert_eq!(
            passing["data"]["status"],
            json!("passed"),
            "{version}: {passing}"
        );
        assert_eq!(
            passing["data"]["counts"]["pass"],
            json!(2),
            "{version}: {passing}"
        );
        assert_eq!(
            passing["data"]["counts"]["total"],
            json!(2),
            "{version}: {passing}"
        );
        assert_eq!(
            passing["data"]["exit_code"],
            json!(0),
            "{version}: {passing}"
        );
        assert_eq!(
            array(&passing["data"]["cases"]).len(),
            2,
            "{version}: {passing}"
        );

        // Suite mode collects every test_*.lua file, keeps failure names and
        // exit code, and pages the failure records.
        let suite = call(
            &service,
            "debug_run_tests",
            json!({
                "experiment_id": id,
                "runner": "mini",
                "scope": "suite",
                "project_dir": project_path,
                "limit": 1
            }),
        )
        .await?;
        assert_eq!(suite["data"]["complete"], json!(true), "{version}: {suite}");
        assert_eq!(
            suite["data"]["status"],
            json!("failed"),
            "{version}: {suite}"
        );
        assert_eq!(
            suite["data"]["counts"]["total"],
            json!(6),
            "{version}: {suite}"
        );
        assert_eq!(
            suite["data"]["counts"]["pass"],
            json!(4),
            "{version}: {suite}"
        );
        assert_eq!(
            suite["data"]["counts"]["fail"],
            json!(2),
            "{version}: {suite}"
        );
        assert_eq!(suite["data"]["exit_code"], json!(1), "{version}: {suite}");
        let names: Vec<&str> = array(&suite["data"]["failures"])
            .iter()
            .filter_map(|failure| failure["name"].as_str())
            .collect();
        assert_eq!(names.len(), 1, "{version}: {suite}");
        assert!(names[0].contains("fail "), "{version}: {suite}");
        assert_eq!(suite["page"]["total"], json!(2), "{version}: {suite}");
        assert_eq!(suite["page"]["next_cursor"], json!(1), "{version}: {suite}");
        let run_id = suite["data"]["run_id"].as_str().unwrap().to_string();
        let second_page = call(
            &service,
            "debug_run_tests",
            json!({ "experiment_id": id, "run_id": run_id, "cursor": 1, "limit": 1 }),
        )
        .await?;
        assert_eq!(
            second_page["page"]["returned"],
            json!(1),
            "{version}: {second_page}"
        );
        assert_eq!(
            second_page["data"]["counts"]["total"],
            json!(6),
            "{version}: {second_page}"
        );

        // A single failing file still preserves failure details and exit code.
        let failing = call(
            &service,
            "debug_run_tests",
            json!({ "experiment_id": id, "runner": "mini", "file": "tests/test_fail.lua" }),
        )
        .await?;
        assert_eq!(
            failing["data"]["counts"]["fail"],
            json!(2),
            "{version}: {failing}"
        );
        assert_eq!(
            failing["data"]["exit_code"],
            json!(1),
            "{version}: {failing}"
        );
        assert_eq!(
            failing["data"]["complete"],
            json!(true),
            "{version}: {failing}"
        );

        // Case and at_location selection remain available for both versions.
        let selectable = call(
            &service,
            "debug_run_tests",
            json!({ "experiment_id": id, "runner": "mini", "file": "tests/test_select.lua" }),
        )
        .await?;
        let selectable_cases = array(&selectable["data"]["cases"]);
        assert_eq!(selectable_cases.len(), 2, "{version}: {selectable}");
        let second_id = selectable_cases
            .iter()
            .find(|case| {
                case["id"]
                    .as_str()
                    .is_some_and(|id| id.contains("second case"))
            })
            .and_then(|case| case["id"].as_str())
            .expect("second case id")
            .to_string();
        let by_case = call(
            &service,
            "debug_run_tests",
            json!({
                "experiment_id": id,
                "runner": "mini",
                "scope": "case",
                "file": "tests/test_select.lua",
                "case_id": second_id
            }),
        )
        .await?;
        assert_eq!(
            by_case["data"]["counts"]["pass"],
            json!(1),
            "{version}: {by_case}"
        );
        assert_eq!(
            by_case["data"]["counts"]["total"],
            json!(1),
            "{version}: {by_case}"
        );
        let location_line =
            std::fs::read_to_string(project_path.clone() + "/tests/test_select.lua")?
                .lines()
                .position(|line| line.contains("MiniTest.expect.equality(2, 2)"))
                .unwrap()
                + 1;
        let by_location = call(
            &service,
            "debug_run_tests",
            json!({
                "experiment_id": id,
                "runner": "mini",
                "scope": "at_location",
                "file": "tests/test_select.lua",
                "line": location_line
            }),
        )
        .await?;
        assert_eq!(
            by_location["data"]["counts"]["pass"],
            json!(1),
            "{version}: {by_location}"
        );
        assert_eq!(
            by_location["data"]["counts"]["total"],
            json!(1),
            "{version}: {by_location}"
        );

        destroy(&service, &id).await?;
    }
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn test_p2_u5_untrusted_mini_sources_are_rejected_before_execution() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let (_project, project_path) = p2_u5_project()?;
    let trusted = std::path::PathBuf::from(fixture("debug/plugins/mini-test-v018"));

    // One changed byte and shadowing names on a higher runtimepath entry are
    // rejected. The rejected content must not appear in the experiment at all.
    let modified = p2_u5_failing_plugin_dir("p2-u5-mod", &trusted, |bytes| {
        let mut changed = bytes.to_vec();
        changed[10] ^= 0x01;
        changed
    })?;
    let shadowed = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                modified.path().display().to_string(),
                trusted.display().to_string(),
                project_path
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let shadowed_id = shadowed["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let rejected = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": shadowed_id, "runner": "mini", "file": "tests/test_pass.lua" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        rejected
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("runner_invalid")),
        "{rejected}"
    );
    assert!(
        rejected.message.contains("does not match a trusted"),
        "{rejected}"
    );
    assert!(rejected.message.contains("v0.18.0"), "{rejected}");
    destroy(&service, &shadowed_id).await?;

    // A plugin-init swap after preflight is caught in the child; the original
    // test file is not executed and the run reports runner_invalid.
    let swap = token_dir("p2-u5-swap");
    std::fs::create_dir_all(swap.path().join("plugin"))?;
    std::fs::write(
        swap.path().join("plugin/swap.lua"),
        r#"local marker = 'p2_u5_swap_marker'
local f = io.open(marker, 'r')
if f then
  f:close()
  local files = vim.api.nvim_get_runtime_file('lua/mini/test.lua', false)
  if files[1] then
    local handle = io.open(files[1], 'ab')
    if handle then
      handle:write('-- swapped after server preflight\n')
      handle:close()
    end
  end
else
  local handle = io.open(marker, 'w')
  if handle then
    handle:write('armed')
    handle:close()
  end
end
"#,
    )?;
    let swapped = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [
                trusted.display().to_string(),
                swap.path().display().to_string(),
                project_path
            ],
            "confirm_trusted": true
        }),
    )
    .await?;
    let swapped_id = swapped["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let run = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": swapped_id, "runner": "mini", "file": "tests/test_pass.lua" }),
    )
    .await?;
    assert_eq!(run["data"]["status"], json!("error"), "{run}");
    assert_eq!(run["data"]["reason"], json!("runner_invalid"), "{run}");
    assert_eq!(run["data"]["complete"], json!(false), "{run}");
    assert_eq!(run["data"]["counts"]["pass"], json!(0), "{run}");
    assert_eq!(run["data"]["counts"]["error"], json!(1), "{run}");
    assert!(
        run["data"]["stderr_tail"]
            .as_str()
            .unwrap_or("")
            .contains("runner_invalid")
            || !array(&run["data"]["failures"]).is_empty(),
        "{run}"
    );
    destroy(&service, &swapped_id).await?;

    // Missing module stays runner_missing; the simplified stub stays invalid.
    let minimal = create(
        &service,
        json!({
            "mode": "minimal",
            "files": [std::path::Path::new(&project_path).join("tests/test_pass.lua")]
        }),
    )
    .await?;
    let minimal_id = minimal["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let missing = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": minimal_id, "runner": "mini", "file": "test_pass.lua" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        missing
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("runner_missing")),
        "{missing}"
    );
    destroy(&service, &minimal_id).await?;

    let stub = create(
        &service,
        json!({
            "mode": "custom",
            "plugin_dirs": [fixture("debug/plugins/test-fixture"), project_path],
            "confirm_trusted": true
        }),
    )
    .await?;
    let stub_id = stub["data"]["experiment_id"].as_str().unwrap().to_string();
    let stub_error = call(
        &service,
        "debug_run_tests",
        json!({ "experiment_id": stub_id, "runner": "mini", "file": "tests/test_pass.lua" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        stub_error
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("runner_invalid")),
        "{stub_error}"
    );
    destroy(&service, &stub_id).await?;
    service.cancel().await?;
    Ok(())
}

// =============================================================================
// P2 U6: sandbox failure ownership and resource deltas
// =============================================================================

#[tokio::test]
async fn test_p2_u6_confirmation_refusals_leave_existing_resources_untouched() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let dirs_before = private_dirs()?;
    let existing = create(&service, json!({ "mode": "minimal" })).await?;
    let existing_id = existing["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let existing_pid = existing["data"]["pid"].as_u64().unwrap() as u32;
    let existing_root = existing["data"]["private_root"]
        .as_str()
        .unwrap()
        .to_string();
    let dirs_with_existing = private_dirs()?;
    let mut pids_with_existing = processes_with("nvim-mcp-dbg-")?;
    pids_with_existing.sort();
    assert!(pids_with_existing.contains(&existing_pid));

    let config = fixture("debug/replay/init.lua");
    let plugin_a = fixture("debug/plugins/bisect/plugin-a");
    let plugin_b = fixture("debug/plugins/bisect/plugin-b");
    let plan_arguments = json!({
        "action": "plan",
        "mode": "custom",
        "config_path": config,
        "plugin_dirs": [plugin_a, plugin_b]
    });
    let plan = call(&service, "debug_sandbox", plan_arguments).await?;
    let digest = plan["data"]["plan"]["trust_digest"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(plan["data"]["plan"]["ttl_ms"], json!(900000));
    assert_eq!(plan["data"]["plan"]["startup_timeout_ms"], json!(60000));

    // Plan and create must use the same effective inputs. Every mismatch is
    // refused before an experiment id is allocated or a child is spawned.
    let refusals = [
        json!({
            "action": "create", "mode": "custom", "config_path": config,
            "plugin_dirs": [plugin_a, plugin_b],
            "ttl_ms": 1000,
            "confirm_trusted": true, "trust_digest": digest
        }),
        json!({
            "action": "create", "mode": "custom", "config_path": config,
            "plugin_dirs": [plugin_a, plugin_b],
            "startup_timeout_ms": 1000,
            "confirm_trusted": true, "trust_digest": digest
        }),
        json!({
            "action": "create", "mode": "custom", "config_path": config,
            "plugin_dirs": [plugin_b, plugin_a],
            "confirm_trusted": true, "trust_digest": digest
        }),
        json!({
            "action": "create", "mode": "custom", "config_path": config,
            "plugin_dirs": [plugin_a, plugin_b],
            "confirm_trusted": true, "trust_digest": "stale-digest"
        }),
        json!({
            "action": "create", "mode": "custom", "config_path": config,
            "plugin_dirs": [plugin_a, plugin_b],
            "confirm_trusted": false, "trust_digest": digest
        }),
    ];
    let results = futures::future::join_all(
        refusals
            .iter()
            .cloned()
            .map(|arguments| call(&service, "debug_sandbox", arguments)),
    )
    .await;
    for (index, result) in results.into_iter().enumerate() {
        let error = result.expect_err(&format!("refusal {index} must be denied"));
        let data = error.data.as_ref().expect("structured refusal");
        assert_eq!(
            data["error_type"],
            json!("confirmation_required"),
            "{index}: {error}"
        );
        assert!(data["plan"]["trust_digest"].is_string(), "{index}: {error}");
    }

    // The existing experiment, its process and the directory set are unchanged.
    assert_eq!(
        private_dirs()?,
        dirs_with_existing,
        "confirmation refusals created or removed directories"
    );
    let mut pids_after = processes_with("nvim-mcp-dbg-")?;
    pids_after.sort();
    assert_eq!(
        pids_after, pids_with_existing,
        "confirmation refusals started or stopped sandbox children"
    );
    assert!(
        process_exists(existing_pid)?,
        "existing experiment child exited"
    );
    assert!(std::path::Path::new(&existing_root).is_dir());
    let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    let experiments = array(&listed["data"]["experiments"]);
    assert_eq!(experiments.len(), 1, "{listed}");
    assert_eq!(experiments[0]["experiment_id"], json!(existing_id));
    let still_works = run(
        &service,
        &existing_id,
        json!([{ "type": "assert", "lua": "1 + 1 == 2", "op": "eq", "value": true }]),
    )
    .await?;
    assert_eq!(still_works["data"]["run"]["completed"], json!(true));

    // A new plan with the changed values can be confirmed and cleaned up.
    let changed_plan = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "plan",
            "mode": "custom",
            "config_path": config,
            "plugin_dirs": [plugin_b, plugin_a],
            "ttl_ms": 1000,
            "startup_timeout_ms": 1000
        }),
    )
    .await?;
    let changed_digest = changed_plan["data"]["plan"]["trust_digest"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(changed_digest, digest);
    let created = call(
        &service,
        "debug_sandbox",
        json!({
            "action": "create",
            "mode": "custom",
            "config_path": config,
            "plugin_dirs": [plugin_b, plugin_a],
            "ttl_ms": 1000,
            "startup_timeout_ms": 1000,
            "confirm_trusted": true,
            "trust_digest": changed_digest
        }),
    )
    .await?;
    let created_id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(created["data"]["ttl_ms"], json!(1000));
    destroy(&service, &created_id).await?;

    destroy(&service, &existing_id).await?;
    assert!(
        private_dirs()? <= dirs_before,
        "U6 test leaked private directories"
    );
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn test_p2_u6_cancel_after_spawn_before_registration_reaps_child() -> TestResult {
    let _serial = serial();
    let dirs_before = private_dirs()?;
    let marker_dir = token_dir("u6-cancel-marker");
    let marker = marker_dir.path().join("pid.txt");
    let config = token_dir("u6-cancel-init");
    let init = format!(
        "vim.fn.writefile({{tostring(vim.fn.getpid())}}, [[{}]])\n{}",
        marker.display(),
        BUSY_INIT
    );
    std::fs::write(config.path().join("init.lua"), init)?;
    let spec = SandboxSpec {
        mode: Some(SandboxMode::UserConfig),
        config_path: Some(config.path().to_path_buf()),
        ..Default::default()
    };
    let options = Default::default();
    let mut future = Box::pin(Sandbox::create("u6-cancel", &spec, &options));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if marker.exists() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child did not write its pid marker before cancellation"
        );
        if let Ok(result) = tokio::time::timeout(Duration::from_millis(25), &mut future).await {
            match result {
                Ok(_) => panic!("launch unexpectedly succeeded before cancellation"),
                Err(error) => panic!("launch unexpectedly failed before cancellation: {error}"),
            }
        }
    }
    let pid: u32 = std::fs::read_to_string(&marker)?.trim().parse()?;
    // Dropping the pending create future is cancellation before the sandbox
    // handle is registered in the session.
    drop(future);
    assert!(!process_exists(pid)?, "cancelled launch left pid {pid}");
    assert_eq!(
        private_dirs()?,
        dirs_before,
        "cancelled launch leaked its private directory"
    );
    Ok(())
}

// =============================================================================
// U1: guarded prompt recovery in a real persistent UI
// =============================================================================

const PROMPT_IDENTITY_LUA: &str = r#"
local mode = vim.api.nvim_get_mode()
return {
    mode = mode.mode,
    blocking = mode.blocking,
    mode1 = vim.fn.mode(1),
    statusmsg = tostring(vim.v.statusmsg or ""),
    window = vim.api.nvim_get_current_win(),
    buffer = vim.api.nvim_get_current_buf(),
    prompt_sequence = _G.PromptFixture.snapshot().prompt_sequence,
}
"#;

const PROMPT_GUARD_CONSUME_LUA: &str = r#"
local params = vim.json.decode(...)
local expected = params.expected or {}
local function read()
    local mode = vim.api.nvim_get_mode()
    return {
        mode = mode.mode,
        blocking = mode.blocking,
        mode1 = vim.fn.mode(1),
        statusmsg = tostring(vim.v.statusmsg or ""),
        window = vim.api.nvim_get_current_win(),
        buffer = vim.api.nvim_get_current_buf(),
        prompt_sequence = _G.PromptFixture.snapshot().prompt_sequence,
    }
end
local current = read()
for _, key in ipairs({
    "mode",
    "blocking",
    "mode1",
    "statusmsg",
    "window",
    "buffer",
    "prompt_sequence",
}) do
    if current[key] ~= expected[key] then
        return {
            performed = false,
            reason = "prompt_changed",
            current = current,
            expected = expected,
        }
    end
end
if current.mode ~= "r" then
    return { performed = false, reason = "not_hit_enter", current = current }
end
local again = read()
if again.mode ~= current.mode
    or again.blocking ~= current.blocking
    or again.prompt_sequence ~= current.prompt_sequence
    or again.statusmsg ~= current.statusmsg
then
    return {
        performed = false,
        reason = "prompt_changed_during_check",
        current = again,
    }
end
vim.api.nvim_input("\r")
return { performed = true, sent = "\r", identity = current }
"#;

async fn prompt_sandbox(token: &str) -> Result<Sandbox, Box<dyn std::error::Error>> {
    let config = token_dir(token);
    let fixture_path = fixture("debug/prompt_fixture.lua");
    std::fs::write(
        config.path().join("init.lua"),
        format!(
            "package.loaded['prompt_fixture'] = dofile({fixture_path:?})\n_G.PromptFixture = require('prompt_fixture')\n"
        ),
    )?;
    let spec = SandboxSpec {
        mode: Some(SandboxMode::UserConfig),
        config_path: Some(config.path().to_path_buf()),
        ui_backend: Some(UiBackend::Persistent),
        cols: Some(80),
        rows: Some(24),
        ..Default::default()
    };
    Sandbox::create(token, &spec, &Default::default())
        .await
        .map_err(|error| format!("sandbox did not start: {error}").into())
}

async fn prompt_identity(sandbox: &Sandbox) -> Result<Value, String> {
    sandbox
        .eval(PROMPT_IDENTITY_LUA, &json!({}), Duration::from_secs(2))
        .await
}

async fn wait_for_prompt_mode(sandbox: &Sandbox, wanted: &str) -> Result<Value, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last;
    loop {
        match prompt_identity(sandbox).await {
            Ok(state) => {
                if state["mode"] == wanted {
                    return Ok(state);
                }
                last = state;
            }
            Err(error) => {
                last = json!({ "probe_error": error });
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "mode {wanted} was not observed within 5s; last state: {last}"
            ));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn prompt_guard_consume(sandbox: &Sandbox, expected: &Value) -> Result<Value, String> {
    sandbox
        .eval(
            PROMPT_GUARD_CONSUME_LUA,
            &json!({ "expected": expected }),
            Duration::from_secs(2),
        )
        .await
}

async fn prompt_snapshot(sandbox: &Sandbox) -> Result<Value, String> {
    sandbox
        .eval(
            "return _G.PromptFixture.snapshot()",
            &json!({}),
            Duration::from_secs(2),
        )
        .await
}

async fn prompt_input(sandbox: &Sandbox, keys: &str) -> Result<Value, String> {
    sandbox
        .eval(
            "local params = vim.json.decode(...); vim.api.nvim_input(params.keys); return { sent = params.keys }",
            &json!({ "keys": keys }),
            Duration::from_secs(2),
        )
        .await
}

#[tokio::test]
#[traced_test]
async fn test_u1_prompt_fixture_manual_release_preserves_single_effect() -> TestResult {
    let _serial = serial();
    let dirs_before = private_dirs()?;
    let sandbox = prompt_sandbox("prompt-manual").await?;

    // Proof of the controlled UI boundary: exactly one external UI, the
    // default one-line command area and no terminal attached to the sandbox.
    let boundary = sandbox
        .eval(
            r#"
local channels = vim.api.nvim_list_chans()
local rpc = 0
for _, channel in ipairs(channels) do
    if channel.rpc then
        rpc = rpc + 1
    end
end
return {
    ui_count = #vim.api.nvim_list_uis(),
    rpc_channels = rpc,
    cmdheight = vim.o.cmdheight,
    terminal_buffers = #vim.tbl_filter(function(buf)
        return vim.bo[buf].buftype == "terminal"
    end, vim.api.nvim_list_bufs()),
}
"#,
            &json!({}),
            Duration::from_secs(2),
        )
        .await?;
    assert_eq!(boundary["ui_count"], json!(1), "{boundary}");
    assert_eq!(boundary["cmdheight"], json!(1), "{boundary}");
    assert_eq!(boundary["terminal_buffers"], json!(0), "{boundary}");

    let started = Instant::now();
    let (rpc, observed) = tokio::join!(
        async {
            sandbox
                .eval(
                    "return _G.PromptFixture.update()",
                    &json!({}),
                    Duration::from_secs(8),
                )
                .await
        },
        async {
            let identity = wait_for_prompt_mode(&sandbox, "r").await?;
            let prompt_at = started.elapsed();
            let during = prompt_snapshot(&sandbox).await?;
            let output_at = started.elapsed();
            prompt_input(&sandbox, "\r").await?;
            Ok::<_, String>((identity, during, prompt_at, output_at))
        }
    );
    let returned_at = started.elapsed();

    let (identity, during, prompt_at, output_at) = observed?;
    let value = rpc?;
    assert_eq!(value, json!(1), "the Lua call returns its own result");
    assert_eq!(identity["mode"], json!("r"), "{identity}");
    assert_eq!(identity["blocking"], json!(false), "{identity}");
    // The side effect was visible while the original RPC was still pending.
    assert_eq!(during["updates"], json!(1), "{during}");
    assert!(prompt_at <= output_at && output_at <= returned_at);
    // The prompt is gone and no input leaked into a later prompt.
    let after = wait_for_prompt_mode(&sandbox, "n").await?;
    assert_eq!(after["prompt_sequence"], json!(1), "{after}");
    assert_eq!(prompt_snapshot(&sandbox).await?["updates"], json!(1));
    drop(sandbox);
    assert!(private_dirs()? <= dirs_before, "private directories leaked");
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_u1_guarded_dismissal_consumes_once_and_leaves_next_selector_empty() -> TestResult {
    let _serial = serial();
    let sandbox = prompt_sandbox("prompt-auto").await?;

    let (rpc, dismissed) = tokio::join!(
        async {
            sandbox
                .eval(
                    "return _G.PromptFixture.update()",
                    &json!({}),
                    Duration::from_secs(8),
                )
                .await
        },
        async {
            let first = wait_for_prompt_mode(&sandbox, "r").await?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            let confirmation = prompt_identity(&sandbox).await?;
            assert_eq!(confirmation["mode"], json!("r"), "{confirmation}");
            assert_eq!(
                confirmation["prompt_sequence"], first["prompt_sequence"],
                "the prompt must remain the same one"
            );
            prompt_guard_consume(&sandbox, &confirmation).await
        }
    );
    assert_eq!(rpc?, json!(1));
    let action = dismissed?;
    assert_eq!(action["performed"], json!(true), "{action}");
    assert_eq!(action["sent"], json!("\r"), "{action}");
    assert_eq!(action["identity"]["mode"], json!("r"), "{action}");
    wait_for_prompt_mode(&sandbox, "n").await?;

    // The very next confirmation selector must stay unanswered: the guarded
    // action is consumed once and never answers a new prompt.
    sandbox
        .eval(
            "return _G.PromptFixture.schedule_confirm(50)",
            &json!({}),
            Duration::from_secs(2),
        )
        .await?;
    let selector = wait_for_prompt_mode(&sandbox, "r?").await?;
    assert_eq!(selector["mode"], json!("r?"), "{selector}");
    tokio::time::sleep(Duration::from_millis(350)).await;
    let snapshot = prompt_snapshot(&sandbox).await?;
    assert_eq!(snapshot["confirms"], json!(1), "{snapshot}");
    assert!(
        snapshot["confirm_choice"].is_null(),
        "the selector must remain unselected: {snapshot}"
    );
    // Clean up the open selector without choosing an option.
    prompt_input(&sandbox, "\u{1b}").await?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let final_snapshot = prompt_snapshot(&sandbox).await?;
    assert_eq!(
        final_snapshot["updates"],
        json!(1),
        "the update must have run exactly once: {final_snapshot}"
    );
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_u1_stale_guarded_action_refuses_manual_second_and_switched_prompts() -> TestResult {
    let _serial = serial();
    let sandbox = prompt_sandbox("prompt-stale").await?;

    // Case 1: manual Enter arrives before the guarded action.
    let (rpc, stale) = tokio::join!(
        async {
            sandbox
                .eval(
                    "return _G.PromptFixture.update()",
                    &json!({}),
                    Duration::from_secs(8),
                )
                .await
        },
        async {
            let first = wait_for_prompt_mode(&sandbox, "r").await?;
            prompt_input(&sandbox, "\r").await?;
            wait_for_prompt_mode(&sandbox, "n").await?;
            let result = prompt_guard_consume(&sandbox, &first).await?;
            Ok::<_, String>((first, result))
        }
    );
    assert_eq!(rpc?, json!(1));
    let (first_identity, rejected) = stale?;
    assert_eq!(rejected["performed"], json!(false), "{rejected}");
    assert_eq!(rejected["reason"], json!("prompt_changed"), "{rejected}");
    assert_eq!(prompt_snapshot(&sandbox).await?["updates"], json!(1));

    // Case 2: a second prompt with the same fixture text appears before the
    // stale action runs; the prompt sequence rejects the old identity.
    let (rpc, second) = tokio::join!(
        async {
            sandbox
                .eval(
                    "return _G.PromptFixture.message()",
                    &json!({}),
                    Duration::from_secs(8),
                )
                .await
        },
        async {
            let second = wait_for_prompt_mode(&sandbox, "r").await?;
            assert_ne!(
                second["prompt_sequence"], first_identity["prompt_sequence"],
                "second prompt must have a new sequence"
            );
            let result = prompt_guard_consume(&sandbox, &first_identity).await?;
            assert_eq!(result["performed"], json!(false), "{result}");
            assert_eq!(result["reason"], json!("prompt_changed"), "{result}");
            // The second prompt is still waiting; release it manually.
            prompt_input(&sandbox, "\r").await?;
            Ok::<_, String>(())
        }
    );
    rpc?;
    second?;
    wait_for_prompt_mode(&sandbox, "n").await?;

    // Case 3: a scheduled confirmation selector replaces a verified candidate
    // while the guarded decision is in flight.
    let (rpc, switched) = tokio::join!(
        async {
            sandbox
                .eval(
                    "return _G.PromptFixture.update()",
                    &json!({}),
                    Duration::from_secs(8),
                )
                .await
        },
        async {
            let candidate = wait_for_prompt_mode(&sandbox, "r").await?;
            sandbox
                .eval(
                    "return _G.PromptFixture.schedule_confirm(80)",
                    &json!({}),
                    Duration::from_secs(2),
                )
                .await?;
            tokio::time::sleep(Duration::from_millis(250)).await;
            let current = prompt_identity(&sandbox).await?;
            let result = prompt_guard_consume(&sandbox, &candidate).await?;
            assert_eq!(result["performed"], json!(false), "{result}");
            assert_eq!(result["reason"], json!("prompt_changed"), "{result}");
            assert_eq!(current["mode"], json!("r?"), "{current}");
            // The confirmation selector has received no automatic choice.
            let unanswered = prompt_snapshot(&sandbox).await?;
            assert_eq!(unanswered["confirms"], json!(1), "{unanswered}");
            assert!(
                unanswered["confirm_choice"].is_null(),
                "the selector must stay unanswered: {unanswered}"
            );
            // Cancel the selector, then release any remaining hit-enter prompt.
            prompt_input(&sandbox, "\u{1b}").await?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            if prompt_identity(&sandbox).await?["mode"] == json!("r") {
                prompt_input(&sandbox, "\r").await?;
            }
            Ok::<_, String>(())
        }
    );
    assert_eq!(rpc?, json!(2), "the original update result is preserved");
    switched?;
    wait_for_prompt_mode(&sandbox, "n").await?;
    let final_snapshot = prompt_snapshot(&sandbox).await?;
    assert_eq!(final_snapshot["updates"], json!(2), "{final_snapshot}");
    assert_ne!(
        final_snapshot["confirm_choice"],
        json!(1),
        "the selector must not receive an automatic Yes: {final_snapshot}"
    );
    assert_ne!(
        final_snapshot["confirm_choice"],
        json!(2),
        "the selector must not receive an automatic No: {final_snapshot}"
    );
    Ok(())
}

// =============================================================================
// U4: guarded prompt dismissal on working and experiment paths
// =============================================================================

mod u4_prompt_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use rmcp::handler::server::wrapper::Parameters;

    use crate::NeovimMcpServer;
    use crate::server::tools::{ExecuteLuaRequest, ExecutionStatusRequest};

    use super::*;

    async fn plugin_sandbox(
        token: &str,
        plugin: bool,
        plugin_grant: bool,
    ) -> Result<Sandbox, Box<dyn std::error::Error>> {
        let config = token_dir(token);
        let fixture_path = fixture("debug/prompt_fixture.lua");
        let lua_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lua");
        let mut init = format!(
            "package.loaded['prompt_fixture'] = dofile({fixture_path:?})\n_G.PromptFixture = require('prompt_fixture')\n"
        );
        if plugin {
            let lua_path = format!("{}/?.lua;", lua_dir.display());
            init.push_str(&format!(
                "package.path = {lua_path:?} .. package.path\nlocal ui = require('nvim-mcp.ui')\nui.configure_prompt_recovery({{ auto_dismiss = {} }})\n",
                if plugin_grant { "true" } else { "false" }
            ));
        }
        std::fs::write(config.path().join("init.lua"), init)?;
        let spec = SandboxSpec {
            mode: Some(SandboxMode::UserConfig),
            config_path: Some(config.path().to_path_buf()),
            ui_backend: Some(UiBackend::Persistent),
            cols: Some(80),
            rows: Some(24),
            ..Default::default()
        };
        Sandbox::create(token, &spec, &Default::default())
            .await
            .map_err(|error| format!("sandbox did not start: {error}").into())
    }

    fn payload(result: rmcp::model::CallToolResult) -> Value {
        let text = result
            .content
            .first()
            .and_then(|content| content.as_text())
            .map(|content| content.text.clone())
            .expect("tool result text");
        serde_json::from_str(&text).expect("JSON result")
    }

    async fn exec(
        server: &NeovimMcpServer,
        code: &str,
        timeout_ms: u64,
        interaction: &str,
    ) -> Result<Value, rmcp::ErrorData> {
        exec_with_format(server, code, None, timeout_ms, interaction).await
    }

    async fn exec_with_format(
        server: &NeovimMcpServer,
        code: &str,
        format: Option<&str>,
        timeout_ms: u64,
        interaction: &str,
    ) -> Result<Value, rmcp::ErrorData> {
        server
            .exec_lua(Parameters(ExecuteLuaRequest {
                connection_id: "u4-conn".to_string(),
                code: code.to_string(),
                format: format.map(str::to_string),
                timeout_ms: Some(timeout_ms),
                interaction: Some(interaction.to_string()),
            }))
            .await
            .map(payload)
    }

    async fn status(
        server: &NeovimMcpServer,
        execution_id: Option<String>,
        after_revision: Option<u64>,
        wait_ms: Option<u64>,
    ) -> Result<Value, rmcp::ErrorData> {
        server
            .execution_status(Parameters(ExecutionStatusRequest {
                connection_id: "u4-conn".to_string(),
                execution_id,
                action: None,
                after_revision,
                wait_ms,
            }))
            .await
            .map(payload)
    }

    async fn plugin_consumed(sandbox: &Sandbox) -> u64 {
        sandbox
            .eval(
                "local ok, ui = pcall(require, 'nvim-mcp.ui'); if not ok then return { consumed_total = -1 } end; local obs = ui.prompt_observe(); return { consumed_total = obs.consumed_total or 0 }",
                &json!({}),
                Duration::from_secs(2),
            )
            .await
            .expect("prompt observation")["consumed_total"]
            .as_u64()
            .expect("consumed_total")
    }

    async fn release_prompt(sandbox: &Sandbox, keys: &str) {
        sandbox
            .eval(
                "local params = vim.json.decode(...); vim.api.nvim_input(params.keys); return true",
                &json!({ "keys": keys }),
                Duration::from_secs(2),
            )
            .await
            .expect("input");
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    #[tokio::test]
    #[traced_test]
    async fn test_u4_working_instance_plugin_guarded_consume_positive() -> TestResult {
        let _serial = serial();
        let sandbox = plugin_sandbox("u4-working-positive", true, true).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()))
            .with_prompt_recovery(true);
        server.install_client("u4-conn", Arc::new(sandbox.client().clone()));
        let started = Instant::now();
        let result = exec(
            &server,
            "return _G.PromptFixture.update()",
            6_000,
            "auto_dismiss",
        )
        .await?;
        assert!(
            started.elapsed() < Duration::from_millis(2_500),
            "guarded dismissal should complete well before the deadline: {:?}",
            started.elapsed()
        );
        assert_eq!(result["status"], "succeeded", "{result}");
        assert_eq!(result["result"], 1, "{result}");
        assert_eq!(result["action"]["attempted"], true, "{result}");
        assert_eq!(result["action"]["performed"], true, "{result}");
        assert_eq!(result["action"]["reason"], "consumed", "{result}");
        assert_eq!(
            result["action"]["source"], "plugin_guarded_consume",
            "{result}"
        );
        assert_eq!(result["action"]["prompt"]["mode"], "r", "{result}");
        assert_eq!(result["action"]["prompt"]["blocking"], false, "{result}");
        assert_eq!(plugin_consumed(&sandbox).await, 1);

        // The immediately following confirmation selector stays unanswered.
        sandbox
            .eval(
                "return _G.PromptFixture.schedule_confirm(30)",
                &json!({}),
                Duration::from_secs(2),
            )
            .await?;
        let selector = wait_for_prompt_mode(&sandbox, "r?").await?;
        assert_eq!(selector["mode"], "r?", "{selector}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let snapshot = sandbox
            .eval(
                "return _G.PromptFixture.snapshot()",
                &json!({}),
                Duration::from_secs(2),
            )
            .await?;
        assert_eq!(snapshot["updates"], 1, "{snapshot}");
        assert_eq!(snapshot["confirms"], 1, "{snapshot}");
        assert!(snapshot["confirm_choice"].is_null(), "{snapshot}");
        assert_eq!(plugin_consumed(&sandbox).await, 1);
        release_prompt(&sandbox, "\u{1b}").await;
        Ok(())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_u4_working_instance_rejects_missing_grants_revocation_and_cancelled_request()
    -> TestResult {
        let _serial = serial();

        // Server local grant missing: observe only, no input is sent.
        let sandbox = plugin_sandbox("u4-server-grant-missing", true, true).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()));
        server.install_client("u4-conn", Arc::new(sandbox.client().clone()));
        let result = exec(
            &server,
            "return _G.PromptFixture.update()",
            3_000,
            "auto_dismiss",
        )
        .await?;
        assert_eq!(result["status"], "waiting_for_input", "{result}");
        assert_eq!(result["action"]["attempted"], false, "{result}");
        assert_eq!(result["action"]["performed"], false, "{result}");
        assert_eq!(
            result["action"]["reason"], "server_grant_missing",
            "{result}"
        );
        assert_eq!(result["action"]["source"], "server_local_grant", "{result}");
        assert_eq!(plugin_consumed(&sandbox).await, 0);
        let execution_id = result["execution_id"].as_str().unwrap().to_string();
        release_prompt(&sandbox, "\r").await;
        let done = status(&server, Some(execution_id), Some(100), Some(2_000)).await?;
        assert_eq!(done["status"], "succeeded", "{done}");
        assert_eq!(done["result"], 1, "{done}");
        assert_eq!(done["action"]["reason"], "server_grant_missing", "{done}");

        // Target plugin local grant missing.
        let sandbox = plugin_sandbox("u4-plugin-grant-missing", true, false).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()))
            .with_prompt_recovery(true);
        server.install_client("u4-conn", Arc::new(sandbox.client().clone()));
        let result = exec_with_format(
            &server,
            "return _G.PromptFixture.update()",
            Some("auto"),
            3_000,
            "auto_dismiss",
        )
        .await?;
        assert_eq!(result["status"], "waiting_for_input", "{result}");
        assert_eq!(
            result["action"]["reason"], "plugin_grant_missing",
            "{result}"
        );
        assert_eq!(result["action"]["source"], "target_plugin", "{result}");
        assert_eq!(result["action"]["performed"], false, "{result}");
        assert_eq!(plugin_consumed(&sandbox).await, 0);
        release_prompt(&sandbox, "\r").await;

        // Target plugin missing entirely.
        let sandbox = plugin_sandbox("u4-plugin-missing", false, false).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()))
            .with_prompt_recovery(true);
        server.install_client("u4-conn", Arc::new(sandbox.client().clone()));
        let result = exec(
            &server,
            "return _G.PromptFixture.update()",
            3_000,
            "auto_dismiss",
        )
        .await?;
        assert_eq!(result["status"], "waiting_for_input", "{result}");
        assert_eq!(result["action"]["reason"], "plugin_missing", "{result}");
        assert_eq!(result["action"]["performed"], false, "{result}");
        release_prompt(&sandbox, "\r").await;

        // Grant revoked between the two confirmation samples: no input sent.
        let sandbox = plugin_sandbox("u4-grant-revoked", true, true).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()))
            .with_prompt_recovery(true);
        server.install_client("u4-conn", Arc::new(sandbox.client().clone()));
        let result = exec(
            &server,
            "return _G.PromptFixture.update_with_scheduled_revoke(550)",
            3_000,
            "auto_dismiss",
        )
        .await?;
        assert_eq!(result["status"], "waiting_for_input", "{result}");
        assert_eq!(result["action"]["performed"], false, "{result}");
        assert!(
            matches!(
                result["action"]["reason"].as_str(),
                Some("plugin_grant_missing") | Some("prompt_changed")
            ),
            "{result}"
        );
        assert_eq!(plugin_consumed(&sandbox).await, 0);
        release_prompt(&sandbox, "\r").await;

        // Cancelling the initial MCP request revokes the automatic permission
        // before the prompt confirmation, so nothing is consumed.
        let sandbox = plugin_sandbox("u4-request-cancelled", true, true).await?;
        let server = NeovimMcpServer::with_connect_mode(Some("manual".to_string()))
            .with_prompt_recovery(true);
        server.install_client("u4-conn", Arc::new(sandbox.client().clone()));
        let task_server = server.clone();
        let handle = tokio::spawn(async move {
            task_server
                .exec_lua(Parameters(ExecuteLuaRequest {
                    connection_id: "u4-conn".to_string(),
                    code: "return _G.PromptFixture.update()".to_string(),
                    format: None,
                    timeout_ms: Some(4_000),
                    interaction: Some("auto_dismiss".to_string()),
                }))
                .await
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        handle.abort();
        let _ = handle.await;
        tokio::time::sleep(Duration::from_millis(750)).await;
        let listed = status(&server, None, None, None).await?;
        let entry = listed["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["status"] == "waiting_for_input")
            .expect("cancelled execution is still listed as waiting");
        let execution_id = entry["execution_id"].as_str().unwrap().to_string();
        let pending = status(&server, Some(execution_id.clone()), None, None).await?;
        assert_eq!(pending["action"]["performed"], false, "{pending}");
        assert!(
            pending["action"]["reason"]
                .as_str()
                .unwrap()
                .contains("cancelled"),
            "{pending}"
        );
        assert_eq!(prompt_identity(&sandbox).await?["mode"], "r");
        assert_eq!(plugin_consumed(&sandbox).await, 0);
        release_prompt(&sandbox, "\r").await;
        let done = status(&server, Some(execution_id), Some(1), Some(2_000)).await?;
        assert_eq!(done["status"], "succeeded", "{done}");
        assert_eq!(done["result"], 1, "{done}");
        Ok(())
    }

    async fn prompt_service_experiment(
        service: &Mcp,
        token: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let config = token_dir(token);
        let fixture_path = fixture("debug/prompt_fixture.lua");
        std::fs::write(
            config.path().join("init.lua"),
            format!(
                "package.loaded['prompt_fixture'] = dofile({fixture_path:?})\n_G.PromptFixture = require('prompt_fixture')\n"
            ),
        )?;
        let created = create(
            service,
            json!({
                "mode": "user_config",
                "config_path": config.path(),
                "ui_backend": "persistent",
                "cols": 80,
                "rows": 24,
                "confirm_trusted": true,
            }),
        )
        .await?;
        Ok(created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_u4_experiment_auto_dismiss_consumes_once_and_keeps_next_selector_empty()
    -> TestResult {
        let _serial = serial();
        let service = mcp_service().await;
        let id = prompt_service_experiment(&service, "u4-exp-positive").await?;

        let run_report = run(
            &service,
            &id,
            json!([{
                "type": "lua",
                "code": "return _G.PromptFixture.update()",
                "auto_dismiss": true
            }]),
        )
        .await?;
        assert_eq!(
            run_report["data"]["run"]["completed"],
            json!(true),
            "{run_report}"
        );
        let step = &run_report["data"]["run"]["steps"][0];
        assert_eq!(step["status"], json!("ok"), "{run_report}");
        assert_eq!(step["result"]["returned"], json!(1), "{run_report}");
        assert_eq!(
            step["result"]["action"]["attempted"],
            json!(true),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["performed"],
            json!(true),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["reason"],
            json!("consumed"),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["source"],
            json!("experiment_guarded_consume"),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["prompt"]["mode"],
            json!("r"),
            "{run_report}"
        );

        // The immediately following confirm selector remains unanswered.
        let scheduled = run(
            &service,
            &id,
            json!([{ "type": "lua", "code": "return _G.PromptFixture.schedule_confirm(30)" }]),
        )
        .await?;
        assert_eq!(
            scheduled["data"]["run"]["completed"],
            json!(true),
            "{scheduled}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        let snapshot = call(
            &service,
            "debug_sandbox",
            json!({
                "action": "run",
                "experiment_id": id,
                "timeout_ms": 1500,
                "steps": [{ "type": "lua", "code": "return _G.PromptFixture.snapshot()" }]
            }),
        )
        .await?;
        assert_eq!(
            snapshot["data"]["run"]["steps"][0]["result"]["returned"]["confirms"],
            json!(1),
            "{snapshot}"
        );
        assert!(
            snapshot["data"]["run"]["steps"][0]["result"]["returned"]["confirm_choice"].is_null(),
            "{snapshot}"
        );
        assert_eq!(
            snapshot["data"]["run"]["steps"][0]["result"]["returned"]["updates"],
            json!(1),
            "{snapshot}"
        );
        destroy(&service, &id).await?;
        service.cancel().await?;
        Ok(())
    }

    #[tokio::test]
    #[traced_test]
    async fn test_u4_experiment_refuses_existing_manual_switched_and_draft_authorization()
    -> TestResult {
        let _serial = serial();
        let service = mcp_service().await;

        // Existing prompt: the auto_dismiss step is not sent at all.
        let id = prompt_service_experiment(&service, "u4-exp-existing").await?;
        let timed = call(
            &service,
            "debug_sandbox",
            json!({
                "action": "run",
                "experiment_id": id,
                "timeout_ms": 450,
                "steps": [{ "type": "lua", "code": "return _G.PromptFixture.update()" }]
            }),
        )
        .await?;
        assert_eq!(timed["data"]["run"]["completed"], json!(false), "{timed}");
        let refused = run(
            &service,
            &id,
            json!([{ "type": "lua", "code": "return 1", "auto_dismiss": true }]),
        )
        .await?;
        let step = &refused["data"]["run"]["steps"][0];
        assert_eq!(step["status"], json!("error"), "{refused}");
        assert_eq!(
            step["result"]["error_type"],
            json!("existing_prompt"),
            "{refused}"
        );
        assert_eq!(step["result"]["status"], json!("not_started"), "{refused}");
        assert_eq!(
            step["result"]["action"]["performed"],
            json!(false),
            "{refused}"
        );
        assert_eq!(
            step["result"]["action"]["reason"],
            json!("existing_prompt"),
            "{refused}"
        );
        destroy(&service, &id).await?;

        // A manual Enter arriving between samples consumes the prompt once;
        // the monitor must not send another input.
        let id = prompt_service_experiment(&service, "u4-exp-manual").await?;
        let run_report = run_steps_with_timeout(
            &service,
            &id,
            json!([{
                "type": "lua",
                "code": "return _G.PromptFixture.update_with_scheduled_enter(550)",
                "auto_dismiss": true
            }]),
            5_000,
        )
        .await?;
        let step = &run_report["data"]["run"]["steps"][0];
        assert_eq!(step["status"], json!("ok"), "{run_report}");
        assert_eq!(step["result"]["returned"], json!(1), "{run_report}");
        assert_eq!(
            step["result"]["action"]["attempted"],
            json!(false),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["performed"],
            json!(false),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["reason"],
            json!("prompt_changed"),
            "{run_report}"
        );
        let snapshot = run(
            &service,
            &id,
            json!([{ "type": "lua", "code": "return _G.PromptFixture.snapshot()" }]),
        )
        .await?;
        assert_eq!(
            snapshot["data"]["run"]["steps"][0]["result"]["returned"]["updates"],
            json!(1),
            "{snapshot}"
        );
        destroy(&service, &id).await?;

        // A timer switching to a confirmation selector rejects the stale
        // candidate and leaves the selector unanswered.
        let id = prompt_service_experiment(&service, "u4-exp-switched").await?;
        let run_report = run_steps_with_timeout(
            &service,
            &id,
            json!([{
                "type": "lua",
                "code": "return _G.PromptFixture.update_with_scheduled_confirm(550)",
                "auto_dismiss": true
            }]),
            1_200,
        )
        .await?;
        let step = &run_report["data"]["run"]["steps"][0];
        assert_eq!(
            step["result"]["action"]["attempted"],
            json!(false),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["performed"],
            json!(false),
            "{run_report}"
        );
        assert_eq!(
            step["result"]["action"]["reason"],
            json!("not_hit_enter"),
            "{run_report}"
        );
        let snapshot = call(
            &service,
            "debug_sandbox",
            json!({
                "action": "run",
                "experiment_id": id,
                "timeout_ms": 1500,
                "steps": [{ "type": "lua", "code": "return _G.PromptFixture.snapshot()" }]
            }),
        )
        .await?;
        assert_eq!(
            snapshot["data"]["run"]["steps"][0]["result"]["returned"]["confirms"],
            json!(1),
            "{snapshot}"
        );
        assert!(
            snapshot["data"]["run"]["steps"][0]["result"]["returned"]["confirm_choice"].is_null(),
            "{snapshot}"
        );
        destroy(&service, &id).await?;

        // Recorded draft replay cannot inherit auto_dismiss authorization.
        let id = prompt_service_experiment(&service, "u4-exp-draft").await?;
        let refused = call(
            &service,
            "debug_reproduce_issue",
            json!({
                "experiment_id": id,
                "steps": [{ "type": "lua", "code": "return 1", "auto_dismiss": true }],
                "draft": {
                    "session_id": "s",
                    "draft_hash": "h",
                    "config_digest": "c",
                    "confirm": true
                }
            }),
        )
        .await
        .unwrap_err();
        let data = refused.data.expect("structured refusal");
        assert_eq!(data["error_type"], "draft_auto_dismiss_forbidden", "{data}");
        destroy(&service, &id).await?;
        service.cancel().await?;
        Ok(())
    }

    async fn run_steps_with_timeout(
        service: &Mcp,
        experiment_id: &str,
        steps: Value,
        timeout_ms: u64,
    ) -> Result<Value, ToolError> {
        call(
            service,
            "debug_sandbox",
            json!({
                "action": "run",
                "experiment_id": experiment_id,
                "steps": steps,
                "timeout_ms": timeout_ms
            }),
        )
        .await
    }
}

// =============================================================================
// Theme screen inspection (U5)
// =============================================================================

#[tokio::test]
#[traced_test]
async fn theme_get_screen_reads_persistent_frame_colors_and_float() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "clean",
            "ui_backend": "persistent",
            "rows": 10,
            "cols": 40
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let report = run(
        &service,
        &id,
        json!([
            {
                "type": "lua",
                "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'BODY-TEXT'}); vim.api.nvim_set_hl(0, 'ThemeBody', { fg = 0x102030, bg = 0x405060, bold = true }); local ns = vim.api.nvim_create_namespace('theme_u5_body'); vim.api.nvim_buf_set_extmark(0, ns, 0, 0, { end_row = 0, end_col = 9, hl_group = 'ThemeBody' }); return true"
            },
            {
                "type": "lua",
                "code": "local b = vim.api.nvim_create_buf(false, true); vim.api.nvim_buf_set_lines(b, 0, -1, false, {'FLOAT'}); vim.api.nvim_set_hl(0, 'ThemeFloat', { fg = 0xA0B0C0, bg = 0xD0E0F0 }); local ns = vim.api.nvim_create_namespace('theme_u5_float'); vim.api.nvim_buf_set_extmark(b, ns, 0, 0, { end_row = 0, end_col = 5, hl_group = 'ThemeFloat' }); vim.api.nvim_open_win(b, false, { relative = 'editor', row = 2, col = 2, width = 12, height = 1, style = 'minimal' }); vim.cmd('redraw!'); return true"
            },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(report["data"]["run"]["completed"], json!(true), "{report}");
    let result = call(&service, "theme_get_screen", json!({ "experiment_id": id })).await?;
    let frame_id = result["data"]["frame_id"]
        .as_str()
        .expect("frame id")
        .to_string();
    assert!(!frame_id.is_empty(), "{result}");
    assert_eq!(result["data"]["backend"], json!("persistent"));
    assert_eq!(
        result["data"]["frame_size"],
        json!({"width": 40, "height": 10})
    );
    assert_eq!(
        result["data"]["grid_default_colors"]["source"],
        json!("observed")
    );
    assert!(
        result["data"]["grid_background"]["color"].is_string(),
        "{result}"
    );
    assert!(
        result["data"]["cursor_note"]
            .as_str()
            .unwrap_or_default()
            .contains("not inferred"),
        "{result}"
    );
    let lines = result["data"]["lines"].as_array().unwrap();
    let attributes = result["data"]["attributes"].as_object().unwrap();
    let find_run = |needle: &str| {
        lines
            .iter()
            .flat_map(|line| line["runs"].as_array().unwrap())
            .find(|run| run["text"].as_str().unwrap_or_default().contains(needle))
            .unwrap_or_else(|| panic!("missing run containing {needle}: {result}"))
    };
    let body = find_run("BODY");
    let body_attr = &attributes[&body["hl_id"].to_string()];
    assert_eq!(body_attr["foreground"], json!("#102030"), "{body_attr}");
    assert_eq!(body_attr["background"], json!("#405060"), "{body_attr}");
    assert_eq!(
        body_attr["display"]["foreground"]["source"],
        json!("observed")
    );
    assert_eq!(body_attr["styles"], json!(["bold"]));
    let float = find_run("FLOAT");
    let float_attr = &attributes[&float["hl_id"].to_string()];
    assert_eq!(float_attr["foreground"], json!("#A0B0C0"), "{float_attr}");
    assert_eq!(float_attr["background"], json!("#D0E0F0"), "{float_attr}");

    // Frame colors feed the contrast tool; swapping foreground/background
    // yields the same ratio.
    let contrast = call(
        &service,
        "theme_check_contrast",
        json!({
            "pairs": [
                {
                    "id": "direct",
                    "frame_id": frame_id,
                    "foreground": {
                        "color": body_attr["foreground"],
                        "source": body_attr["display"]["foreground"]["source"],
                        "basis": body_attr["display"]["foreground"]["basis"]
                    },
                    "background": {
                        "color": body_attr["background"],
                        "source": body_attr["display"]["background"]["source"]
                    }
                },
                {
                    "id": "swapped",
                    "frame_id": frame_id,
                    "foreground": body_attr["background"],
                    "background": body_attr["foreground"]
                }
            ]
        }),
    )
    .await?;
    let direct = &contrast["data"]["pairs"][0];
    let swapped = &contrast["data"]["pairs"][1];
    assert_eq!(direct["status"], swapped["status"], "{contrast}");
    assert!(
        (direct["ratio"].as_f64().unwrap() - swapped["ratio"].as_f64().unwrap()).abs() < 1e-12,
        "{contrast}"
    );

    // Reading the fixed frame by id returns the same frame content.
    let fixed = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": id, "frame_id": frame_id }),
    )
    .await?;
    assert_eq!(fixed["data"]["lines"], result["data"]["lines"]);
    assert_eq!(fixed["data"]["frame_id"], json!(frame_id));

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_get_screen_frames_keep_old_colors_and_update_new_frames() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "clean",
            "ui_backend": "persistent",
            "rows": 8,
            "cols": 30
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let report = run(
        &service,
        &id,
        json!([
            {
                "type": "lua",
                "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'COLOR'}); vim.api.nvim_set_hl(0, 'ThemeBody', { fg = 0x102030, bg = 0x405060 }); local ns = vim.api.nvim_create_namespace('theme_u5_frame'); vim.api.nvim_buf_set_extmark(0, ns, 0, 0, { end_row = 0, end_col = 5, hl_group = 'ThemeBody' }); vim.api.nvim_set_hl(0, 'Normal', { fg = 0xFFFFFF, bg = 0x000000 }); vim.cmd('redraw!'); return true"
            },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(report["data"]["run"]["completed"], json!(true), "{report}");
    let first = call(&service, "theme_get_screen", json!({ "experiment_id": id })).await?;
    let first_frame = first["data"]["frame_id"]
        .as_str()
        .expect("frame id")
        .to_string();

    let report2 = run(
        &service,
        &id,
        json!([
            {
                "type": "lua",
                "code": "vim.api.nvim_set_hl(0, 'ThemeBody', { fg = 0xF0E0D0, bg = 0x112233 }); vim.api.nvim_set_hl(0, 'Normal', { fg = 0x111111, bg = 0xFFFFFF }); vim.cmd('redraw!'); return true"
            },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(
        report2["data"]["run"]["completed"],
        json!(true),
        "{report2}"
    );
    let latest = call(&service, "theme_get_screen", json!({ "experiment_id": id })).await?;
    let second_frame = latest["data"]["frame_id"]
        .as_str()
        .expect("frame id")
        .to_string();
    assert_ne!(first_frame, second_frame);

    // Re-reading the older fixed frame keeps its original colors and defaults.
    let old = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": id, "frame_id": first_frame }),
    )
    .await?;
    let old_body = old["data"]["lines"][0]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["text"] == json!("COLOR"))
        .expect("COLOR run");
    let old_attr = &old["data"]["attributes"][&old_body["hl_id"].to_string()];
    assert_eq!(old_attr["foreground"], json!("#102030"), "{old_attr}");
    assert_eq!(old_attr["background"], json!("#405060"), "{old_attr}");
    assert_eq!(
        old["data"]["grid_default_colors"]["background"],
        json!("#000000"),
        "{old}"
    );
    assert_eq!(old["data"]["grid_background"]["color"], json!("#000000"));

    // The newer frame carries the redefined colors and default background.
    let new = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": id, "frame_id": second_frame }),
    )
    .await?;
    let new_body = new["data"]["lines"][0]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["text"] == json!("COLOR"))
        .expect("COLOR run");
    let new_attr = &new["data"]["attributes"][&new_body["hl_id"].to_string()];
    assert_eq!(new_attr["foreground"], json!("#F0E0D0"), "{new_attr}");
    assert_eq!(new_attr["background"], json!("#112233"), "{new_attr}");
    assert_eq!(
        new["data"]["grid_default_colors"]["background"],
        json!("#FFFFFF"),
        "{new}"
    );

    destroy(&service, &id).await?;
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_get_screen_regions_paginate_fixed_frames_without_drift() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "clean",
            "ui_backend": "persistent",
            "rows": 8,
            "cols": 30
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let report = run(
        &service,
        &id,
        json!([
            {
                "type": "lua",
                "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'中文ab', 'line-two', 'line-three'}); vim.api.nvim_set_hl(0, 'ThemeWide', { fg = 0xAA0000 }); local ns = vim.api.nvim_create_namespace('theme_u5_wide'); vim.api.nvim_buf_set_extmark(0, ns, 0, 3, { end_row = 0, end_col = 6, hl_group = 'ThemeWide' }); vim.cmd('redraw!'); return true"
            },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(report["data"]["run"]["completed"], json!(true), "{report}");
    let full_line = call(
        &service,
        "theme_get_screen",
        json!({
            "experiment_id": id,
            "region": {"row": 0, "col": 0, "width": 8, "height": 1}
        }),
    )
    .await?;
    let first_frame = full_line["data"]["frame_id"]
        .as_str()
        .expect("frame id")
        .to_string();
    let runs = full_line["data"]["lines"][0]["runs"].as_array().unwrap();
    let wide_first = runs
        .iter()
        .find(|run| run["text"] == json!("中"))
        .expect("中 run");
    assert_eq!(wide_first["col"], json!(0));
    assert_eq!(wide_first["width"], json!(2));
    let wide_second = runs
        .iter()
        .find(|run| run["text"] == json!("文"))
        .expect("文 run");
    assert_eq!(
        wide_second["col"],
        json!(2),
        "wide glyph column must not drift"
    );
    assert_eq!(wide_second["width"], json!(2));
    let ascii = runs
        .iter()
        .find(|run| {
            run["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("ab"))
        })
        .expect("ab run");
    assert_eq!(ascii["col"], json!(4));
    assert!(
        ascii["width"].as_u64().unwrap() >= 2,
        "ab run covers at least two cells: {ascii}"
    );

    // Starting at the continuation cell is refused as a region boundary.
    let boundary = call(
        &service,
        "theme_get_screen",
        json!({
            "experiment_id": id,
            "region": {"row": 0, "col": 1, "width": 1, "height": 1}
        }),
    )
    .await
    .expect_err("continuation cell start must be a boundary error");
    assert_eq!(
        boundary
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("region_boundary")),
        "{boundary:?}"
    );

    // Starting at the next wide glyph keeps its absolute display column.
    let after_wide = call(
        &service,
        "theme_get_screen",
        json!({
            "experiment_id": id,
            "region": {"row": 0, "col": 2, "width": 2, "height": 1}
        }),
    )
    .await?;
    assert_eq!(after_wide["data"]["region"]["col"], json!(2));
    let wide_run = &after_wide["data"]["lines"][0]["runs"][0];
    assert_eq!(wide_run["col"], json!(2));
    assert_eq!(wide_run["text"], json!("文"));
    assert_eq!(wide_run["width"], json!(2));
    let attr = &after_wide["data"]["attributes"][&wide_run["hl_id"].to_string()];
    assert_eq!(attr["foreground"], json!("#AA0000"));

    // Pagination binds the resolved frame even when a newer frame arrives.
    let first_page = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": id, "limit": 1 }),
    )
    .await?;
    let token = first_page["page"]["next_cursor"]
        .as_str()
        .expect("screen page token")
        .to_string();
    assert_eq!(first_page["data"]["frame_id"], json!(first_frame));

    let report2 = run(
        &service,
        &id,
        json!([
            {
                "type": "lua",
                "code": "vim.api.nvim_buf_set_lines(0, 1, 2, false, {'CHANGED'}); vim.cmd('redraw!'); return true"
            },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(
        report2["data"]["run"]["completed"],
        json!(true),
        "{report2}"
    );
    let latest_after = call(&service, "theme_get_screen", json!({ "experiment_id": id })).await?;
    let second_frame = latest_after["data"]["frame_id"]
        .as_str()
        .expect("frame id")
        .to_string();
    assert_ne!(first_frame, second_frame);

    let second_page = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": id, "limit": 1, "cursor": token }),
    )
    .await?;
    assert_eq!(
        second_page["data"]["frame_id"],
        json!(first_frame),
        "continuation must read the fixed first frame"
    );
    assert_eq!(second_page["data"]["lines"][0]["row"], json!(1));
    let second_page_text: String = second_page["data"]["lines"][0]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|run| run["text"].as_str())
        .collect();
    assert!(
        second_page_text.contains("line-two"),
        "new frame content must not mix into old frame pages: {second_page}"
    );
    assert!(!second_page_text.contains("CHANGED"));

    // Walking every page keeps one frame id and covers the region rows once.
    let mut cursor: Option<String> = None;
    let mut rows = Vec::new();
    let mut pages = 0usize;
    loop {
        let mut arguments = json!({ "experiment_id": id, "limit": 1 });
        if let Some(token) = &cursor {
            arguments["cursor"] = json!(token);
        }
        let page = call(&service, "theme_get_screen", arguments).await?;
        pages += 1;
        assert!(pages <= 8, "height 8 should finish within 8 pages");
        assert_eq!(page["data"]["frame_id"], json!(second_frame));
        for line in array(&page["data"]["lines"]) {
            rows.push(line["row"].as_u64().unwrap());
        }
        cursor = page["page"]["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(rows, (0..8).collect::<Vec<u64>>());
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_get_screen_isolates_sessions_and_reports_capability_and_lease() -> TestResult {
    let _serial = serial();
    let service = mcp_service().await;
    let other_service = mcp_service().await;
    let created = create(
        &service,
        json!({
            "mode": "clean",
            "ui_backend": "persistent",
            "rows": 6,
            "cols": 20
        }),
    )
    .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let other = create(
        &service,
        json!({
            "mode": "clean",
            "ui_backend": "persistent",
            "rows": 6,
            "cols": 20
        }),
    )
    .await?;
    let other_id = other["data"]["experiment_id"].as_str().unwrap().to_string();
    let report = run(
        &service,
        &id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'FRAME'}); vim.cmd('redraw!'); return true" },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(report["data"]["run"]["completed"], json!(true), "{report}");
    let frame_id = report["data"]["run"]["steps"][1]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Cross-session and unknown experiment identifiers return the same
    // unavailable error so existence is not leaked.
    let cross_session = call(
        &other_service,
        "theme_get_screen",
        json!({ "experiment_id": id }),
    )
    .await
    .expect_err("other session must not read the experiment");
    let unknown = call(
        &other_service,
        "theme_get_screen",
        json!({ "experiment_id": "exp-does-not-exist" }),
    )
    .await
    .expect_err("unknown experiment must be unavailable");
    assert_eq!(cross_session.message, unknown.message);
    assert_eq!(cross_session.data, unknown.data);
    assert_eq!(
        cross_session
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("experiment_unavailable"))
    );

    // A frame belonging to another experiment in the same session.
    let cross_experiment = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": other_id, "frame_id": frame_id }),
    )
    .await
    .expect_err("other experiment frame must be rejected");
    assert_eq!(
        cross_experiment
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("cross_experiment_frame")),
        "{cross_experiment:?}"
    );

    // An older generation reference is stale.
    let stale_id = frame_id
        .rsplit_once(":g")
        .and_then(|(prefix, rest)| {
            rest.split_once(':').map(|(generation, seq)| {
                let generation: u64 = generation.parse().unwrap_or(1);
                format!("{prefix}:g{}:{}", generation.saturating_sub(1), seq)
            })
        })
        .expect("frame id carries generation");
    let stale = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": id, "frame_id": stale_id }),
    )
    .await
    .expect_err("stale generation must be rejected");
    assert_eq!(
        stale.data.as_ref().and_then(|data| data.get("error_type")),
        Some(&json!("stale_generation")),
        "{stale:?}"
    );

    // Destroyed experiment reports a closed error inside the same session.
    destroy(&service, &other_id).await?;
    let closed = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": other_id }),
    )
    .await
    .expect_err("destroyed experiment must be closed");
    assert_eq!(
        closed.data.as_ref().and_then(|data| data.get("error_type")),
        Some(&json!("experiment_closed")),
        "{closed:?}"
    );

    // PTY and temporary backends do not provide grid color attributes.
    for (backend, expected) in [("pty", "pty"), ("temporary", "temporary")] {
        let experiment = create(
            &service,
            json!({
                "mode": "clean",
                "ui_backend": backend,
                "rows": 6,
                "cols": 20
            }),
        )
        .await?;
        let experiment_id = experiment["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();
        let missing = call(
            &service,
            "theme_get_screen",
            json!({ "experiment_id": experiment_id }),
        )
        .await
        .expect_err("backend without color attributes must be rejected");
        assert_eq!(
            missing
                .data
                .as_ref()
                .and_then(|data| data.get("error_type")),
            Some(&json!("unsupported_capability")),
            "{missing:?}"
        );
        assert_eq!(
            missing.data.as_ref().and_then(|data| data.get("backend")),
            Some(&json!(expected)),
            "{missing:?}"
        );
        destroy(&service, &experiment_id).await?;
    }

    // Reading a frame never renews the experiment lease: the sandbox expires
    // after its TTL even though the screen was read just before the reaper.
    let lease = create(
        &service,
        json!({
            "mode": "clean",
            "ui_backend": "persistent",
            "rows": 6,
            "cols": 20,
            "ttl_ms": 600
        }),
    )
    .await?;
    let lease_id = lease["data"]["experiment_id"].as_str().unwrap().to_string();
    let lease_run = run(
        &service,
        &lease_id,
        json!([
            { "type": "lua", "code": "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'LEASE'}); vim.cmd('redraw!'); return true" },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(lease_run["data"]["run"]["completed"], json!(true));
    let lease_frame = lease_run["data"]["run"]["steps"][1]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();
    tokio::time::sleep(Duration::from_millis(800)).await;
    let before_reap = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": lease_id, "frame_id": lease_frame }),
    )
    .await?;
    assert_eq!(before_reap["data"]["frame_id"], json!(lease_frame));
    let listed = call(&service, "debug_sandbox", json!({ "action": "list" })).await?;
    let lease_entry = listed["data"]["experiments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["experiment_id"] == json!(lease_id))
        .expect("lease record remains listed until final cleanup");
    assert_eq!(lease_entry["expired"], json!(true), "{listed}");
    assert_eq!(lease_entry["reclaimed"], json!(true), "{listed}");
    let expired = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": lease_id }),
    )
    .await
    .expect_err("expired sandbox must report expiry");
    assert_eq!(
        expired
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("experiment_expired")),
        "{expired:?}"
    );

    // Evicting the bounded history makes the old fixed frame reference fail
    // explicitly instead of falling back to a newer frame.
    let evict = run(
        &service,
        &id,
        json!([
            {
                "type": "lua",
                "code": "for index = 1, 40 do vim.api.nvim_buf_set_lines(0, 0, 1, false, { tostring(index) }); vim.cmd('redraw!'); vim.wait(5) end return true"
            },
            { "type": "screen" }
        ]),
    )
    .await?;
    assert_eq!(evict["data"]["run"]["completed"], json!(true), "{evict}");
    let evicted = call(
        &service,
        "theme_get_screen",
        json!({ "experiment_id": id, "frame_id": frame_id }),
    )
    .await
    .expect_err("evicted frame must fail explicitly");
    assert_eq!(
        evicted
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("frame_evicted")),
        "{evicted:?}"
    );

    destroy(&service, &id).await?;
    service.cancel().await?;
    other_service.cancel().await?;
    Ok(())
}
