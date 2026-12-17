//! Independent stdio lifecycle tests for debug sandboxes: process trees,
//! directory ownership and failure cleanup are observed from outside the
//! server process, in an isolated TMPDIR.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::McpSession;
use serde_json::{Value, json};

fn manifest_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture(name: &str) -> String {
    manifest_root()
        .join("src/testdata/debug")
        .join(name)
        .display()
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcInfo {
    pid: u32,
    ppid: u32,
    start: String,
    command: String,
}

fn process_snapshot(token: &str) -> Result<Vec<ProcInfo>, Box<dyn std::error::Error>> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,lstart=,command="])
        .output()?;
    if !output.status.success() {
        return Err(format!("ps failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut found = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.contains(token) {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() < 8 {
            continue;
        }
        let pid = tokens[0].parse::<u32>()?;
        let ppid = tokens[1].parse::<u32>()?;
        let start = tokens[2..7].join(" ");
        let command = tokens[7..].join(" ");
        found.push(ProcInfo {
            pid,
            ppid,
            start,
            command,
        });
    }
    found.sort_by_key(|process| process.pid);
    Ok(found)
}

fn process_table_by_pid(token: &str) -> Result<BTreeMap<u32, String>, Box<dyn std::error::Error>> {
    Ok(process_snapshot(token)?
        .into_iter()
        .map(|process| (process.pid, process.start))
        .collect())
}

fn collect_sandbox_dirs(
    dir: &Path,
    root: &Path,
    out: &mut BTreeSet<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            if name.starts_with("nvim-mcp-dbg-") && !name.starts_with("nvim-mcp-dbg-test-") {
                out.insert(
                    path.strip_prefix(root)
                        .unwrap_or(&path)
                        .display()
                        .to_string(),
                );
            }
            collect_sandbox_dirs(&path, root, out)?;
        }
    }
    Ok(())
}

fn sandbox_dirs(root: &Path) -> Result<BTreeSet<String>, Box<dyn std::error::Error>> {
    let mut dirs = BTreeSet::new();
    collect_sandbox_dirs(root, root, &mut dirs)?;
    Ok(dirs)
}

fn process_exists(pid: u32) -> bool {
    let status = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status();
    matches!(status, Ok(status) if status.success())
}

fn tool_payload(value: &Value) -> Value {
    let text = value
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("");
    serde_json::from_str(text).unwrap_or(Value::Null)
}

async fn raw_call(
    session: &mut McpSession,
    name: &str,
    arguments: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let id = session
        .send_call(name, arguments)
        .await
        .map_err(std::io::Error::other)?;
    let mut responses = session
        .read_responses(&[id])
        .await
        .map_err(std::io::Error::other)?;
    let value = responses
        .remove(&id)
        .ok_or_else(|| std::io::Error::other("missing response"))?;
    if let Some(error) = value.get("error") {
        return Err(Box::new(std::io::Error::other(error.to_string())));
    }
    Ok(tool_payload(&value))
}

async fn expect_tool_error(
    session: &mut McpSession,
    name: &str,
    arguments: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let id = session
        .send_call(name, arguments)
        .await
        .map_err(std::io::Error::other)?;
    let mut responses = session
        .read_responses(&[id])
        .await
        .map_err(std::io::Error::other)?;
    let value = responses
        .remove(&id)
        .ok_or_else(|| std::io::Error::other("missing response"))?;
    match value.get("error") {
        Some(error) => Ok(error.get("data").cloned().unwrap_or(Value::Null)),
        None => Err(format!("expected a tool error, got {value}").into()),
    }
}

async fn plan_and_digest(
    session: &mut McpSession,
    arguments: Value,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut plan_args = arguments;
    plan_args["action"] = json!("plan");
    let plan = raw_call(session, "debug_sandbox", plan_args).await?;
    plan["data"]["plan"]["trust_digest"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "plan missing trust_digest".into())
}

#[tokio::test]
async fn confirmation_refusals_do_not_change_process_or_directory_baseline()
-> Result<(), Box<dyn std::error::Error>> {
    let isolated = tempfile::tempdir()?;
    let token = isolated
        .path()
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    let temp_env = [("TMPDIR", token.as_str())];

    // An unrelated user Neovim instance that must survive every refusal and
    // the server disconnect.
    let user_sock = isolated.path().join("user-nvim.sock");
    let mut user_nvim = tokio::process::Command::new("nvim")
        .args(["--headless", "-n", "-i", "NONE", "--clean", "--listen"])
        .arg(&user_sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let user_pid = user_nvim.id().expect("user nvim pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !user_sock.exists() {
        if Instant::now() >= deadline {
            return Err("user nvim did not listen".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let before_server = process_table_by_pid(&token)?;
    assert!(before_server.contains_key(&user_pid));

    let mut session =
        McpSession::start_with_options(&["--connect", "auto"], &temp_env, Some(isolated.path()))
            .await?;
    let after_connect = process_table_by_pid(&token)?;
    assert_eq!(
        after_connect, before_server,
        "auto-connect without project instances must not spawn Neovim"
    );
    assert!(sandbox_dirs(isolated.path())?.is_empty());

    let config = fixture("replay/init.lua");
    let plugin_a = fixture("plugins/bisect/plugin-a");
    let plugin_b = fixture("plugins/bisect/plugin-b");
    let plan_args = json!({
        "mode": "custom",
        "config_path": config,
        "plugin_dirs": [plugin_a, plugin_b]
    });
    let digest = plan_and_digest(&mut session, plan_args.clone()).await?;
    assert_eq!(
        process_table_by_pid(&token)?,
        before_server,
        "plan must not spawn processes"
    );
    assert!(sandbox_dirs(isolated.path())?.is_empty());

    // One existing experiment represents the concurrent group.
    let existing = raw_call(
        &mut session,
        "debug_sandbox",
        json!({ "action": "create", "mode": "minimal" }),
    )
    .await?;
    let existing_id = existing["data"]["experiment_id"]
        .as_str()
        .expect("experiment id")
        .to_string();
    let existing_pid = existing["data"]["pid"].as_u64().expect("pid") as u32;
    let existing_root = existing["data"]["private_root"]
        .as_str()
        .expect("private_root")
        .to_string();
    let dirs_with_existing = sandbox_dirs(isolated.path())?;
    assert_eq!(dirs_with_existing.len(), 1, "{dirs_with_existing:?}");
    let procs_with_existing = process_table_by_pid(&token)?;
    assert!(procs_with_existing.contains_key(&existing_pid));
    assert!(procs_with_existing.contains_key(&user_pid));

    let refusals = vec![
        json!({
            "action": "create", "mode": "custom", "config_path": config,
            "plugin_dirs": [plugin_a, plugin_b], "ttl_ms": 1000,
            "confirm_trusted": true, "trust_digest": digest
        }),
        json!({
            "action": "create", "mode": "custom", "config_path": config,
            "plugin_dirs": [plugin_a, plugin_b], "startup_timeout_ms": 1000,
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
    ];
    // Sequential and parallel retries both stay on the rejection path.
    for arguments in &refusals {
        let data = expect_tool_error(&mut session, "debug_sandbox", arguments.clone()).await?;
        assert_eq!(data["error_type"], json!("confirmation_required"), "{data}");
        assert!(data["plan"]["trust_digest"].is_string(), "{data}");
    }
    let mut ids = Vec::new();
    for arguments in &refusals {
        ids.push(
            session
                .send_call("debug_sandbox", arguments.clone())
                .await?,
        );
    }
    let responses = session.read_responses(&ids).await?;
    for id in &ids {
        let value = responses.get(id).expect("parallel response");
        let error = value
            .get("error")
            .expect("parallel refusal must be an error");
        assert_eq!(
            error["data"]["error_type"],
            json!("confirmation_required"),
            "{value}"
        );
    }

    assert_eq!(
        sandbox_dirs(isolated.path())?,
        dirs_with_existing,
        "refusals changed the directory set"
    );
    assert_eq!(
        process_table_by_pid(&token)?,
        procs_with_existing,
        "refusals changed the process tree or start identities"
    );
    assert!(process_exists(existing_pid));
    assert!(Path::new(&existing_root).is_dir());
    let listed = raw_call(&mut session, "debug_sandbox", json!({ "action": "list" })).await?;
    let experiments = listed["data"]["experiments"]
        .as_array()
        .expect("experiments array");
    assert_eq!(experiments.len(), 1, "{listed}");
    assert_eq!(experiments[0]["experiment_id"], json!(existing_id));

    // Reconfirming the changed plan creates and destroys exactly one new
    // sandbox without disturbing the existing experiment or user Neovim.
    let changed_args = json!({
        "mode": "custom",
        "config_path": config,
        "plugin_dirs": [plugin_b, plugin_a],
        "ttl_ms": 1000,
        "startup_timeout_ms": 1000
    });
    let changed_digest = plan_and_digest(&mut session, changed_args.clone()).await?;
    let mut create_args = changed_args;
    create_args["action"] = json!("create");
    create_args["confirm_trusted"] = json!(true);
    create_args["trust_digest"] = json!(changed_digest);
    let created = raw_call(&mut session, "debug_sandbox", create_args).await?;
    let created_id = created["data"]["experiment_id"]
        .as_str()
        .expect("created id")
        .to_string();
    let created_pid = created["data"]["pid"].as_u64().expect("created pid") as u32;
    assert_ne!(created_pid, existing_pid);
    let destroyed = raw_call(
        &mut session,
        "debug_sandbox",
        json!({ "action": "destroy", "experiment_id": created_id }),
    )
    .await?;
    assert_eq!(destroyed["data"]["status"], json!("closed"), "{destroyed}");
    assert_eq!(destroyed["data"]["cleanup"]["process_reaped"], json!(true));
    assert_eq!(
        destroyed["data"]["cleanup"]["directory_removed"],
        json!(true)
    );
    assert!(!process_exists(created_pid));
    assert_eq!(sandbox_dirs(isolated.path())?, dirs_with_existing);
    assert!(process_exists(existing_pid));
    assert!(process_exists(user_pid));

    // Normal EOF disconnects the server; it must release all session sandboxes
    // without touching the user Neovim instance.
    let status = session.close_stdin_and_wait().await?;
    assert!(status.success(), "server status: {status:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if !process_exists(existing_pid) && sandbox_dirs(isolated.path())?.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "EOF left sandbox process {existing_pid} or dirs {:?}",
                sandbox_dirs(isolated.path())?
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        process_exists(user_pid),
        "user Neovim must survive disconnect"
    );
    let after_disconnect = process_table_by_pid(&token)?;
    assert!(after_disconnect.contains_key(&user_pid));
    assert_eq!(after_disconnect.len(), 1, "{after_disconnect:?}");

    user_nvim.start_kill()?;
    let _ = user_nvim.wait().await;
    Ok(())
}

#[tokio::test]
async fn lost_create_response_and_startup_failures_leave_no_residue()
-> Result<(), Box<dyn std::error::Error>> {
    let isolated = tempfile::tempdir()?;
    let token = isolated
        .path()
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    let temp_env = [("TMPDIR", token.as_str())];

    let mut session =
        McpSession::start_with_options(&["--connect", "manual"], &temp_env, None).await?;
    let baseline = sandbox_dirs(isolated.path())?;
    assert!(baseline.is_empty());

    // Spawn-time exit and handshake timeout failures report cleanup and leave
    // the process/directory baseline unchanged.
    let quit = isolated.path().join("quit-init");
    std::fs::create_dir_all(&quit)?;
    std::fs::write(quit.join("init.lua"), "vim.cmd('cquit 1')")?;
    let quit_args = json!({
        "mode": "user_config", "config_path": quit, "confirm_trusted": true
    });
    let quit_digest = plan_and_digest(&mut session, quit_args.clone()).await?;
    let mut quit_create = quit_args;
    quit_create["action"] = json!("create");
    quit_create["trust_digest"] = json!(quit_digest);
    let failed = expect_tool_error(&mut session, "debug_sandbox", quit_create).await?;
    assert_eq!(
        failed["error_type"],
        json!("sandbox_start_failed"),
        "{failed}"
    );
    assert_eq!(failed["cleanup"]["process_reaped"], json!(true), "{failed}");
    assert_eq!(
        failed["cleanup"]["directory_removed"],
        json!(true),
        "{failed}"
    );
    assert_eq!(failed["residual_pid"], Value::Null, "{failed}");
    assert!(sandbox_dirs(isolated.path())?.is_empty());
    assert!(process_table_by_pid(&token)?.is_empty());

    let hang = isolated.path().join("hang-init");
    std::fs::create_dir_all(&hang)?;
    std::fs::write(
        hang.join("init.lua"),
        "local t = vim.uv.hrtime() while vim.uv.hrtime() - t < 60e9 do end",
    )?;
    let hang_args = json!({
        "mode": "user_config", "config_path": hang,
        "confirm_trusted": true, "startup_timeout_ms": 700
    });
    let hang_digest = plan_and_digest(&mut session, hang_args.clone()).await?;
    let mut hang_create = hang_args;
    hang_create["action"] = json!("create");
    hang_create["trust_digest"] = json!(hang_digest);
    let timed_out = expect_tool_error(&mut session, "debug_sandbox", hang_create).await?;
    assert_eq!(
        timed_out["error_type"],
        json!("sandbox_start_failed"),
        "{timed_out}"
    );
    assert_eq!(timed_out["stage"], json!("handshake"), "{timed_out}");
    assert_eq!(
        timed_out["cleanup"]["process_reaped"],
        json!(true),
        "{timed_out}"
    );
    assert_eq!(
        timed_out["cleanup"]["directory_removed"],
        json!(true),
        "{timed_out}"
    );
    assert_eq!(timed_out["residual_pid"], Value::Null, "{timed_out}");
    assert!(sandbox_dirs(isolated.path())?.is_empty());
    assert!(process_table_by_pid(&token)?.is_empty());

    // Simulate a lost create response: complete create, discard its success
    // payload as if the response never reached the client, then recover the
    // experiment from the same session's list result and destroy it.
    let create_id = session
        .send_call(
            "debug_sandbox",
            json!({ "action": "create", "mode": "minimal" }),
        )
        .await?;
    let mut responses = session.read_responses(&[create_id]).await?;
    let create_value = responses.remove(&create_id).expect("create response");
    assert!(create_value.get("result").is_some(), "{create_value}");
    let _ = tool_payload(&create_value);
    let list = raw_call(&mut session, "debug_sandbox", json!({ "action": "list" })).await?;
    let experiments = list["data"]["experiments"].as_array().expect("experiments");
    let recovered = experiments
        .iter()
        .find(|experiment| experiment["status"] == json!("ready"))
        .expect("registered experiment visible in same session");
    let recovered_id = recovered["experiment_id"]
        .as_str()
        .expect("recovered id")
        .to_string();
    let destroyed = raw_call(
        &mut session,
        "debug_sandbox",
        json!({ "action": "destroy", "experiment_id": recovered_id }),
    )
    .await?;
    assert_eq!(destroyed["data"]["status"], json!("closed"), "{destroyed}");
    assert!(sandbox_dirs(isolated.path())?.is_empty());
    assert!(process_table_by_pid(&token)?.is_empty());

    let status = session.close_stdin_and_wait().await?;
    assert!(status.success(), "server status: {status:?}");
    Ok(())
}
