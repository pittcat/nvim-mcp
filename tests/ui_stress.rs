//! Lightweight lifecycle/stress checks for the UI/terminal release gates
//! (T090/T095/T096 model-level coverage and a short PTY create/observe/destroy
//! cycle). Full S1-S8 thresholds belong to dedicated long-running runners.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

mod common;

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

struct Session {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next_id: u64,
}

impl Session {
    async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let mut child = tokio::process::Command::new(BIN)
            .args(["--connect", "manual"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let init = serde_json::json!({
            "jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"stress","version":"1"}}
        });
        stdin.write_all(format!("{init}\n").as_bytes()).await?;
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await?;
        stdin.flush().await?;
        loop {
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await??
                .expect("line");
            let value: serde_json::Value = serde_json::from_str(&line)?;
            if value.get("id") == Some(&serde_json::json!(0)) {
                break;
            }
        }
        Ok(Self {
            child,
            stdin,
            lines,
            next_id: 1,
        })
    }

    async fn call(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}
        });
        self.stdin
            .write_all(format!("{}\n", request).as_bytes())
            .await?;
        self.stdin.flush().await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let line = tokio::time::timeout(remaining, self.lines.next_line())
                .await??
                .expect("line");
            let value: serde_json::Value = serde_json::from_str(&line)?;
            if value.get("id") != Some(&serde_json::json!(id)) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(format!("tool error: {error}").into());
            }
            let text = value
                .pointer("/result/content/0/text")
                .and_then(|text| text.as_str())
                .unwrap_or("");
            return Ok(serde_json::from_str(text).unwrap_or(serde_json::json!({"text": text})));
        }
    }

    async fn close(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.kill()).await;
        let _ = self.child.wait().await;
    }
}

#[tokio::test]
async fn t095_pty_cycles_create_observe_capture_destroy_without_residue()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = Session::start().await?;
    let mut private_dirs_before = count_private_dirs();
    for round in 0..3 {
        let created = session
            .call(
                "debug_sandbox",
                serde_json::json!({"action":"create","mode":"clean","ui_backend":"pty","cols":40,"rows":12}),
            )
            .await?;
        assert_eq!(created["data"]["status"], serde_json::json!("ready"));
        let id = created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();
        let pid = created["data"]["pid"].as_u64().unwrap() as u32;
        let observed = session
            .call(
                "debug_sandbox",
                serde_json::json!({"action":"observe_terminal","experiment_id":id}),
            )
            .await?;
        assert_eq!(observed["data"]["source"], serde_json::json!("pty"));
        assert_eq!(observed["data"]["cols"], serde_json::json!(40));
        let captured = session
            .call(
                "debug_sandbox",
                serde_json::json!({"action":"capture","experiment_id":id}),
            )
            .await?;
        assert_eq!(captured["data"]["source"], serde_json::json!("pty_render"));
        assert_eq!(captured["data"]["width"], serde_json::json!(40 * 12));
        let destroyed = session
            .call(
                "debug_sandbox",
                serde_json::json!({"action":"destroy","experiment_id":id}),
            )
            .await?;
        assert_eq!(destroyed["data"]["status"], serde_json::json!("closed"));
        assert_eq!(
            destroyed["data"]["cleanup"]["process_reaped"],
            serde_json::json!(true)
        );
        assert_eq!(
            destroyed["data"]["cleanup"]["directory_removed"],
            serde_json::json!(true)
        );
        assert!(!process_exists(pid), "round {round} left pid {pid}");
        let after = count_private_dirs();
        assert!(
            after <= private_dirs_before,
            "round {round} left a private directory: before {private_dirs_before}, after {after}"
        );
        private_dirs_before = after;
    }
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn t090_sessions_are_isolated_for_unknown_handles_and_images()
-> Result<(), Box<dyn std::error::Error>> {
    let mut first = Session::start().await?;
    let mut second = Session::start().await?;
    let a = first
        .call(
            "debug_ui",
            serde_json::json!({
                "action":"observe",
                "handle_id":"ui-does-not-exist"
            }),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        a.contains("unknown_authorization_handle") || a.contains("unknown"),
        "{a}"
    );
    let b = second
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"read_image","image_id":"img-0001"}),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        b.contains("image_not_found") || b.contains("unknown"),
        "{b}"
    );
    first.close().await;
    second.close().await;
    Ok(())
}

fn parse_tool_response(response: &serde_json::Value) -> serde_json::Value {
    if let Some(error) = response.get("error") {
        return serde_json::json!({ "protocol_error": error });
    }
    let text = response
        .pointer("/result/content/0/text")
        .and_then(|text| text.as_str())
        .unwrap_or("");
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::json!({ "text": text }))
}

#[tokio::test]
async fn a8_observe_recover_and_destroy_proceed_while_run_waits()
-> Result<(), Box<dyn std::error::Error>> {
    let mut client = common::McpSession::start().await?;
    let created = client
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"create","mode":"clean","ui_backend":"pty","cols":40,"rows":12}),
        )
        .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let frame = client
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action":"run",
                "experiment_id":id,
                "steps":[{"type":"screen"},{"type":"keys","keys":"iWAITING<Esc>"},{"type":"screen_wait","condition":"text_present","text":"WAITING","timeout_ms":3000}]
            }),
        )
        .await?;
    assert_eq!(frame["data"]["verdict"], serde_json::json!("pass"));
    let old_frame_id = frame["data"]["run"]["steps"][0]["result"]["frame_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Start a long wait on the experiment run lock, then issue independent
    // observe, recover and destroy requests on the same stdio connection.
    let wait_id = client
        .send_call(
            "debug_sandbox",
            serde_json::json!({
                "action":"run",
                "experiment_id":id,
                "timeout_ms":5000,
                "steps":[{"type":"screen_wait","condition":"text_present","text":"NEVER-APPEARS","timeout_ms":4000}]
            }),
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let observe_id = client
        .send_call(
            "debug_sandbox",
            serde_json::json!({"action":"observe_terminal","experiment_id":id}),
        )
        .await?;
    let recover_id = client
        .send_call(
            "debug_sandbox",
            serde_json::json!({"action":"recover","experiment_id":id,"control_key":"enter"}),
        )
        .await?;
    let first = client.read_responses(&[observe_id, recover_id]).await?;
    let observed = parse_tool_response(&first[&observe_id]);
    assert_eq!(
        observed["data"]["source"],
        serde_json::json!("pty"),
        "{observed}"
    );
    assert!(
        observed["data"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("WAITING")
    );
    let recovered = parse_tool_response(&first[&recover_id]);
    assert_eq!(
        recovered["data"]["recovered"]["recovered"],
        serde_json::json!(true)
    );
    assert_eq!(recovered["data"]["auto_retry"], serde_json::json!(false));
    assert_eq!(
        recovered["data"]["input_replayed"],
        serde_json::json!(false)
    );

    let destroy_id = client
        .send_call(
            "debug_sandbox",
            serde_json::json!({"action":"destroy","experiment_id":id}),
        )
        .await?;
    let second = client.read_responses(&[wait_id, destroy_id]).await?;
    let wait_response = parse_tool_response(&second[&wait_id]);
    assert!(
        wait_response["data"]["verdict"] == serde_json::json!("invalid"),
        "{wait_response}"
    );
    let step = &wait_response["data"]["run"]["steps"][0];
    assert_eq!(step["result"]["error_type"], serde_json::json!("cancelled"));
    let destroyed = parse_tool_response(&second[&destroy_id]);
    assert_eq!(
        destroyed["data"]["status"],
        serde_json::json!("closed"),
        "{destroyed}"
    );
    assert_eq!(
        destroyed["data"]["cleanup"]["process_reaped"],
        serde_json::json!(true)
    );
    // Old frames are gone with the experiment.
    let old = client
        .call_raw(
            "debug_sandbox",
            serde_json::json!({
                "action":"run",
                "experiment_id":id,
                "steps":[{"type":"screen","frame_id":old_frame_id}]
            }),
        )
        .await;
    assert!(old.is_err(), "closed experiment must reject old frames");
    client.close().await;
    Ok(())
}

#[tokio::test]
async fn a8_exited_terminal_input_failure_stops_remaining_steps()
-> Result<(), Box<dyn std::error::Error>> {
    let mut client = common::McpSession::start().await?;
    let created = client
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"create","mode":"clean","ui_backend":"pty","cols":40,"rows":12}),
        )
        .await?;
    let id = created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid = created["data"]["pid"].as_u64().unwrap();
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let report = client
        .call(
            "debug_sandbox",
            serde_json::json!({
                "action":"run",
                "experiment_id":id,
                "steps":[
                    {"type":"keys","keys":"iX<Esc>"},
                    {"type":"lua","code":"return 'must not run'"}
                ]
            }),
        )
        .await?;
    assert_eq!(report["data"]["verdict"], serde_json::json!("invalid"));
    assert_eq!(report["data"]["run"]["failed_index"], serde_json::json!(0));
    assert_eq!(report["data"]["run"]["steps"].as_array().unwrap().len(), 1);
    let result = &report["data"]["run"]["steps"][0]["result"];
    assert!(
        result["error_type"] == serde_json::json!("input_outcome_unknown")
            || result["error_type"] == serde_json::json!("terminal_unavailable")
            || result["error_type"] == serde_json::json!("source_lost")
            || result.get("error_type").is_none(),
        "unexpected failure evidence: {result}"
    );
    let _ = client
        .call(
            "debug_sandbox",
            serde_json::json!({"action":"destroy","experiment_id":id}),
        )
        .await;
    client.close().await;
    Ok(())
}

#[tokio::test]
async fn resource_stress_twenty_create_destroy_rounds_restore_baseline()
-> Result<(), Box<dyn std::error::Error>> {
    let mut client = common::McpSession::start().await?;
    let dirs_before = count_private_dirs();
    let mut pids = Vec::new();
    for round in 0..20 {
        let backend = if round % 2 == 0 { "persistent" } else { "pty" };
        let created = client
            .call(
                "debug_sandbox",
                serde_json::json!({
                    "action": "create",
                    "mode": "clean",
                    "ui_backend": backend,
                    "cols": 40,
                    "rows": 12
                }),
            )
            .await?;
        let id = created["data"]["experiment_id"]
            .as_str()
            .unwrap()
            .to_string();
        pids.push(created["data"]["pid"].as_u64().unwrap() as u32);
        let destroyed = client
            .call(
                "debug_sandbox",
                serde_json::json!({"action": "destroy", "experiment_id": id}),
            )
            .await?;
        assert_eq!(destroyed["data"]["status"], serde_json::json!("closed"));
        assert_eq!(
            destroyed["data"]["cleanup"]["process_reaped"],
            serde_json::json!(true)
        );
        assert_eq!(
            destroyed["data"]["cleanup"]["directory_removed"],
            serde_json::json!(true)
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let alive = pids
            .iter()
            .copied()
            .filter(|pid| process_exists(*pid))
            .count();
        let dirs = count_private_dirs();
        if alive == 0 && dirs <= dirs_before {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("leftover processes={alive}, private dirs before={dirs_before} after={dirs}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let listed = client
        .call("debug_sandbox", serde_json::json!({"action": "list"}))
        .await?;
    assert!(
        listed["data"]["experiments"]
            .as_array()
            .map(|items| items.is_empty())
            .unwrap_or(false),
        "experiments remained registered: {listed}"
    );
    client.close().await;
    Ok(())
}

#[tokio::test]
async fn a9_missing_kitty_reports_blocked_without_residue() -> Result<(), Box<dyn std::error::Error>>
{
    let dirs_before = count_private_dirs();
    let mut client =
        common::McpSession::start_with_env(&[("PATH", "/usr/local/bin:/usr/bin:/bin")]).await?;
    let error = client
        .call_raw(
            "debug_sandbox",
            serde_json::json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": "kitty",
                "cols": 40,
                "rows": 12
            }),
        )
        .await
        .expect_err("missing kitty must fail");
    assert!(
        error.to_ascii_lowercase().contains("kitty"),
        "unexpected missing-kitty error: {error}"
    );
    let listed = client
        .call("debug_sandbox", serde_json::json!({"action": "list"}))
        .await?;
    assert!(
        listed["data"]["experiments"]
            .as_array()
            .map(|items| items.is_empty())
            .unwrap_or(false),
        "failed kitty create registered an experiment: {listed}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if count_private_dirs() <= dirs_before {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "missing kitty left private directories: before={dirs_before} after={}",
                count_private_dirs()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    client.close().await;
    Ok(())
}

fn count_private_dirs() -> usize {
    let temp = std::env::temp_dir();
    let mut count = 0;
    let Ok(entries) = std::fs::read_dir(&temp) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("nvim-mcp-sbx-") && entry.path().is_dir() {
            if let Ok(children) = std::fs::read_dir(entry.path()) {
                count += children
                    .flatten()
                    .filter(|child| {
                        let name = child.file_name().to_string_lossy().to_string();
                        name.starts_with("nvim-mcp-dbg-") && !name.starts_with("nvim-mcp-dbg-test-")
                    })
                    .count();
            }
        } else if name.starts_with("nvim-mcp-dbg-") && !name.starts_with("nvim-mcp-dbg-test-") {
            count += 1;
        }
    }
    count
}

fn process_exists(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}
