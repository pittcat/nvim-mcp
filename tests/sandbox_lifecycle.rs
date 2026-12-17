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

fn write_ownership_record(
    dir: &Path,
    id: &str,
    state: &str,
    service: (u32, &str),
    child: Option<(u32, &str)>,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let mut record = json!({
        "format_version": 1,
        "sandbox_id": id,
        "session_id": "old-session",
        "created_at": "2026-12-18T00:00:00.000Z",
        "state": state,
        "service": { "pid": service.0, "start": service.1 },
    });
    if let Some((pid, start)) = child {
        record["child"] = json!({ "pid": pid, "start": start });
    }
    std::fs::write(
        dir.join(".nvim-mcp-ownership.json"),
        serde_json::to_string_pretty(&record)?,
    )?;
    Ok(())
}

type TreeEntry = (String, u64, u128);

fn tree_state(root: &Path) -> Result<Vec<TreeEntry>, Box<dyn std::error::Error>> {
    fn walk(
        dir: &Path,
        base: &Path,
        out: &mut Vec<TreeEntry>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?;
        entries.sort();
        for path in entries {
            let meta = std::fs::symlink_metadata(&path)?;
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            out.push((
                path.strip_prefix(base)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
                meta.len(),
                modified,
            ));
            if meta.is_dir() {
                walk(&path, base, out)?;
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    Ok(out)
}

fn wait_process_gone(pid: u32, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if !process_exists(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !process_exists(pid)
}

fn kill_external(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
}

#[tokio::test]
async fn forced_termination_orphan_listing_and_cleanup_across_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let isolated = tempfile::tempdir()?;
    let token = isolated
        .path()
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    let temp_env = [("TMPDIR", token.as_str())];

    let mut first =
        McpSession::start_with_options(&["--connect", "manual"], &temp_env, None).await?;
    let server_pid = first.pid().expect("server pid");
    let created = raw_call(
        &mut first,
        "debug_sandbox",
        json!({ "action": "create", "mode": "minimal" }),
    )
    .await?;
    let old_id = created["data"]["experiment_id"]
        .as_str()
        .expect("experiment id")
        .to_string();
    let child_pid = created["data"]["pid"].as_u64().expect("child pid") as u32;
    let root = PathBuf::from(
        created["data"]["private_root"]
            .as_str()
            .expect("private root"),
    );
    let root_name = root
        .file_name()
        .expect("root name")
        .to_string_lossy()
        .to_string();
    let record_path = root.join(".nvim-mcp-ownership.json");
    let record_text = std::fs::read_to_string(&record_path)?;
    let record: Value = serde_json::from_str(&record_text)?;
    assert_eq!(record["format_version"], json!(1), "{record}");
    assert_eq!(record["state"], json!("running"), "{record}");
    assert_eq!(record["service"]["pid"], json!(server_pid), "{record}");
    assert_eq!(record["child"]["pid"], json!(child_pid), "{record}");
    let sandbox_id = record["sandbox_id"]
        .as_str()
        .expect("sandbox id")
        .to_string();
    assert_eq!(root_name, format!("nvim-mcp-dbg-{sandbox_id}"));
    assert!(record["session_id"].as_str().is_some());
    assert!(record["created_at"].as_str().is_some());
    for forbidden in ["trust_digest", "config_path", "plugin_dirs", "token"] {
        assert!(
            !record_text.contains(forbidden),
            "ownership record must not contain {forbidden}: {record_text}"
        );
    }

    // Force termination: no destructors or shutdown run in the server.
    first.force_kill().await;
    if !wait_process_gone(server_pid, Duration::from_secs(5)) {
        return Err(format!("forced-terminated server {server_pid} still exists").into());
    }
    assert!(
        process_exists(child_pid),
        "sandbox child should outlive SIGKILL"
    );
    assert!(root.is_dir());

    // A new server session starts with an empty experiment table.
    let mut second =
        McpSession::start_with_options(&["--connect", "manual"], &temp_env, None).await?;
    let old_destroy = expect_tool_error(
        &mut second,
        "debug_sandbox",
        json!({ "action": "destroy", "experiment_id": old_id }),
    )
    .await?;
    assert_eq!(
        old_destroy["error_type"],
        json!("invalid_request"),
        "{old_destroy}"
    );
    let session_list = raw_call(&mut second, "debug_sandbox", json!({ "action": "list" })).await?;
    assert!(
        session_list["data"]["experiments"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );

    // While the child is alive the candidate is reported but not reclaimable
    // and no cleanup digest is issued; cleanup cannot be forced with an old id
    // or an arbitrary digest.
    let alive_list = raw_call(
        &mut second,
        "debug_sandbox",
        json!({ "action": "list_orphans" }),
    )
    .await?;
    let parent = PathBuf::from(alive_list["data"]["parent"].as_str().expect("parent path"));
    let orphans = alive_list["data"]["orphans"]
        .as_array()
        .expect("orphan list");
    let live = orphans
        .iter()
        .find(|entry| entry["directory_name"] == json!(root_name))
        .expect("orphan listed while child alive");
    assert_eq!(live["reclaimable"], json!(false), "{live}");
    assert!(
        live["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "child_alive"),
        "{live}"
    );
    assert!(live.get("cleanup_digest").is_none(), "{live}");
    let rejected = expect_tool_error(
        &mut second,
        "debug_sandbox",
        json!({
            "action": "cleanup_orphan",
            "confirm_cleanup": true,
            "candidate_id": sandbox_id,
            "cleanup_digest": "0".repeat(64)
        }),
    )
    .await?;
    assert_eq!(
        rejected["error_type"],
        json!("orphan_candidate_rejected"),
        "{rejected}"
    );
    assert!(root.is_dir());
    assert!(process_exists(child_pid));

    // Confirm the recorded child exited, then a fresh listing is read-only and
    // issues a session-bound digest.
    kill_external(child_pid);
    assert!(wait_process_gone(child_pid, Duration::from_secs(5)));
    let before_listing = tree_state(&parent)?;
    let ready = raw_call(
        &mut second,
        "debug_sandbox",
        json!({ "action": "list_orphans" }),
    )
    .await?;
    let after_listing = tree_state(&parent)?;
    assert_eq!(
        before_listing, after_listing,
        "list_orphans must not write disk"
    );
    let ready_orphans = ready["data"]["orphans"].as_array().expect("orphans");
    let candidate = ready_orphans
        .iter()
        .find(|entry| entry["directory_name"] == json!(root_name))
        .expect("dead orphan listed");
    assert_eq!(candidate["reclaimable"], json!(true), "{candidate}");
    assert_eq!(candidate["candidate_id"], json!(sandbox_id), "{candidate}");
    assert_eq!(candidate["reasons"], json!([]), "{candidate}");
    assert_eq!(
        candidate["digest_expires_in_ms"],
        json!(300000),
        "{candidate}"
    );
    let digest = candidate["cleanup_digest"]
        .as_str()
        .expect("cleanup digest")
        .to_string();
    assert_eq!(digest.len(), 64);

    // Old experiment ids and path-like values are not accepted as candidates.
    let old_as_candidate = expect_tool_error(
        &mut second,
        "debug_sandbox",
        json!({
            "action": "cleanup_orphan",
            "confirm_cleanup": true,
            "candidate_id": old_id,
            "cleanup_digest": digest
        }),
    )
    .await?;
    assert_eq!(
        old_as_candidate["error_type"],
        json!("orphan_candidate_rejected"),
        "{old_as_candidate}"
    );
    let path_candidate = expect_tool_error(
        &mut second,
        "debug_sandbox",
        json!({
            "action": "cleanup_orphan",
            "confirm_cleanup": true,
            "candidate_id": "../escape",
            "cleanup_digest": digest
        }),
    )
    .await?;
    assert_eq!(
        path_candidate["error_type"],
        json!("invalid_params"),
        "{path_candidate}"
    );
    let no_confirm = expect_tool_error(
        &mut second,
        "debug_sandbox",
        json!({
            "action": "cleanup_orphan",
            "candidate_id": sandbox_id,
            "cleanup_digest": digest
        }),
    )
    .await?;
    assert_eq!(
        no_confirm["error_type"],
        json!("confirmation_required"),
        "{no_confirm}"
    );
    assert!(root.is_dir());

    // Two concurrent cleanup calls with the same digest: at most one succeeds.
    let first_id = second
        .send_call(
            "debug_sandbox",
            json!({
                "action": "cleanup_orphan",
                "confirm_cleanup": true,
                "candidate_id": sandbox_id,
                "cleanup_digest": digest
            }),
        )
        .await?;
    let second_id = second
        .send_call(
            "debug_sandbox",
            json!({
                "action": "cleanup_orphan",
                "confirm_cleanup": true,
                "candidate_id": sandbox_id,
                "cleanup_digest": digest
            }),
        )
        .await?;
    let responses = second.read_responses(&[first_id, second_id]).await?;
    let mut successes = 0;
    let mut rejections = 0;
    for id in [first_id, second_id] {
        let value = responses.get(&id).expect("cleanup response");
        if value.get("error").is_some() {
            let error = &value["error"];
            assert!(
                error["data"]["error_type"] == json!("orphan_candidate_rejected")
                    || error["data"]["error_type"] == json!("orphan_cleanup_failed"),
                "{value}"
            );
            rejections += 1;
        } else {
            let payload = tool_payload(value);
            assert_eq!(payload["data"]["status"], json!("cleaned"), "{payload}");
            assert_eq!(payload["data"]["directory_removed"], json!(true));
            assert_eq!(payload["data"]["record_removed"], json!(true));
            assert_eq!(payload["data"]["processes_verified_exited"], json!(true));
            successes += 1;
        }
    }
    assert_eq!(successes, 1, "exactly one concurrent cleanup may succeed");
    assert_eq!(rejections, 1);
    assert!(!root.exists(), "cleaned orphan directory must be removed");
    assert!(!root.join(".nvim-mcp-ownership.json").exists());
    let final_list = raw_call(
        &mut second,
        "debug_sandbox",
        json!({ "action": "list_orphans" }),
    )
    .await?;
    let remaining = final_list["data"]["orphans"].as_array().unwrap();
    assert!(
        remaining
            .iter()
            .all(|entry| entry["directory_name"] != json!(root_name)),
        "{final_list}"
    );
    let status = second.close_stdin_and_wait().await?;
    assert!(status.success());
    Ok(())
}

#[tokio::test]
async fn active_services_pid_reuse_corrupt_records_and_changed_directories_are_refused()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let isolated = tempfile::tempdir()?;
    let token = isolated
        .path()
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string();
    let temp_env = [("TMPDIR", token.as_str())];

    // Two services run at once: service B must not reclaim service A's live
    // sandbox, and service A's own destroy still works.
    let mut service_a =
        McpSession::start_with_options(&["--connect", "manual"], &temp_env, None).await?;
    let created_a = raw_call(
        &mut service_a,
        "debug_sandbox",
        json!({ "action": "create", "mode": "minimal" }),
    )
    .await?;
    let id_a = created_a["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid_a = created_a["data"]["pid"].as_u64().unwrap() as u32;
    let root_a = PathBuf::from(created_a["data"]["private_root"].as_str().unwrap());
    let name_a = root_a.file_name().unwrap().to_string_lossy().to_string();

    let mut service_b =
        McpSession::start_with_options(&["--connect", "manual"], &temp_env, None).await?;
    let list_b = raw_call(
        &mut service_b,
        "debug_sandbox",
        json!({ "action": "list_orphans" }),
    )
    .await?;
    let parent = PathBuf::from(list_b["data"]["parent"].as_str().unwrap());
    let entry_a = list_b["data"]["orphans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["directory_name"] == json!(name_a))
        .expect("service A sandbox listed by service B")
        .clone();
    assert_eq!(entry_a["reclaimable"], json!(false), "{entry_a}");
    assert!(
        entry_a["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "service_alive"),
        "{entry_a}"
    );
    assert!(entry_a.get("cleanup_digest").is_none(), "{entry_a}");
    let refused = expect_tool_error(
        &mut service_b,
        "debug_sandbox",
        json!({
            "action": "cleanup_orphan",
            "confirm_cleanup": true,
            "candidate_id": entry_a["candidate_id"],
            "cleanup_digest": "f".repeat(64)
        }),
    )
    .await?;
    assert_eq!(
        refused["error_type"],
        json!("orphan_candidate_rejected"),
        "{refused}"
    );
    assert!(root_a.is_dir());
    assert!(process_exists(pid_a));

    let destroyed_a = raw_call(
        &mut service_a,
        "debug_sandbox",
        json!({ "action": "destroy", "experiment_id": id_a }),
    )
    .await?;
    assert_eq!(
        destroyed_a["data"]["status"],
        json!("closed"),
        "{destroyed_a}"
    );
    assert!(!root_a.exists());
    let status_a = service_a.close_stdin_and_wait().await?;
    assert!(status_a.success());

    // Crafted leftover candidates in the same private parent.
    let dead_service = (3_000_000u32, "old-service-start");
    let dead_child = (3_000_001u32, "old-child-start");

    let reused_dir = parent.join("nvim-mcp-dbg-reused0001");
    let service_b_pid = service_b.pid().unwrap();
    write_ownership_record(
        &reused_dir,
        "reused0001",
        "running",
        dead_service,
        Some((service_b_pid, "forged-old-start")),
    )?;
    std::fs::write(reused_dir.join("sentinel.txt"), "keep reused")?;

    let corrupt_dir = parent.join("nvim-mcp-dbg-corrupt0001");
    std::fs::create_dir_all(&corrupt_dir)?;
    std::fs::set_permissions(&corrupt_dir, std::fs::Permissions::from_mode(0o700))?;
    std::fs::write(corrupt_dir.join(".nvim-mcp-ownership.json"), "{broken")?;
    std::fs::write(corrupt_dir.join("sentinel.txt"), "keep corrupt")?;

    let unknown_dir = parent.join("nvim-mcp-dbg-unknown0001");
    std::fs::create_dir_all(&unknown_dir)?;
    std::fs::set_permissions(&unknown_dir, std::fs::Permissions::from_mode(0o700))?;
    std::fs::write(
        unknown_dir.join(".nvim-mcp-ownership.json"),
        serde_json::json!({"format_version": 99, "sandbox_id": "unknown0001"}).to_string(),
    )?;
    std::fs::write(unknown_dir.join("sentinel.txt"), "keep unknown")?;

    let outside = tempfile::tempdir()?;
    let outside_sentinel = outside.path().join("outside.txt");
    std::fs::write(&outside_sentinel, "outside intact")?;
    std::os::unix::fs::symlink(outside.path(), parent.join("nvim-mcp-dbg-link00000001"))?;

    let changed_dir = parent.join("nvim-mcp-dbg-changed001");
    write_ownership_record(
        &changed_dir,
        "changed001",
        "running",
        dead_service,
        Some(dead_child),
    )?;
    std::fs::write(changed_dir.join("sentinel.txt"), "keep changed")?;

    let perm_dir = parent.join("nvim-mcp-dbg-perm0000001");
    let is_root = unsafe { libc::geteuid() == 0 };
    if !is_root {
        write_ownership_record(
            &perm_dir,
            "perm0000001",
            "running",
            dead_service,
            Some(dead_child),
        )?;
        std::fs::write(perm_dir.join("sentinel.txt"), "keep perm")?;
    }

    let scan = raw_call(
        &mut service_b,
        "debug_sandbox",
        json!({ "action": "list_orphans" }),
    )
    .await?;
    let entries = scan["data"]["orphans"].as_array().unwrap();
    let find = |name: &str| {
        entries
            .iter()
            .find(|entry| entry["directory_name"] == json!(name))
            .unwrap_or_else(|| panic!("missing {name} in {entries:?}"))
            .clone()
    };
    let reused = find("nvim-mcp-dbg-reused0001");
    assert_eq!(reused["reclaimable"], json!(false), "{reused}");
    assert!(
        reused["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "child_pid_reused"),
        "{reused}"
    );
    let corrupt = find("nvim-mcp-dbg-corrupt0001");
    assert_eq!(corrupt["reclaimable"], json!(false), "{corrupt}");
    assert!(
        corrupt["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "invalid_record"),
        "{corrupt}"
    );
    let unknown = find("nvim-mcp-dbg-unknown0001");
    assert_eq!(unknown["reclaimable"], json!(false), "{unknown}");
    assert!(
        unknown["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "unknown_record_version"),
        "{unknown}"
    );
    let link = find("nvim-mcp-dbg-link00000001");
    assert_eq!(link["reclaimable"], json!(false), "{link}");
    assert!(
        link["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "symlink"),
        "{link}"
    );
    assert_eq!(
        std::fs::read_to_string(&outside_sentinel)?,
        "outside intact"
    );
    assert_eq!(
        std::fs::read_to_string(reused_dir.join("sentinel.txt"))?,
        "keep reused"
    );
    assert_eq!(
        std::fs::read_to_string(corrupt_dir.join("sentinel.txt"))?,
        "keep corrupt"
    );
    assert_eq!(
        std::fs::read_to_string(unknown_dir.join("sentinel.txt"))?,
        "keep unknown"
    );
    assert_eq!(
        std::fs::read_to_string(changed_dir.join("sentinel.txt"))?,
        "keep changed"
    );

    // Directory replaced after listing: the old digest is rejected as stale
    // and the replacement's sentinel is untouched.
    let changed = find("nvim-mcp-dbg-changed001");
    assert_eq!(changed["reclaimable"], json!(true), "{changed}");
    let changed_digest = changed["cleanup_digest"].as_str().unwrap().to_string();
    std::fs::remove_dir_all(&changed_dir)?;
    write_ownership_record(
        &changed_dir,
        "changed001",
        "running",
        dead_service,
        Some(dead_child),
    )?;
    std::fs::write(changed_dir.join("sentinel.txt"), "replacement fixture")?;
    let stale = expect_tool_error(
        &mut service_b,
        "debug_sandbox",
        json!({
            "action": "cleanup_orphan",
            "confirm_cleanup": true,
            "candidate_id": "changed001",
            "cleanup_digest": changed_digest
        }),
    )
    .await?;
    assert_eq!(
        stale["error_type"],
        json!("orphan_cleanup_failed"),
        "{stale}"
    );
    assert_eq!(stale["reason"], json!("stale_candidate"), "{stale}");
    assert_eq!(
        std::fs::read_to_string(changed_dir.join("sentinel.txt"))?,
        "replacement fixture"
    );

    // Permission failure reports failure and keeps the record; after restoring
    // permissions a fresh listing yields a retryable digest.
    if !is_root {
        let perm = find("nvim-mcp-dbg-perm0000001");
        assert_eq!(perm["reclaimable"], json!(true), "{perm}");
        let perm_digest = perm["cleanup_digest"].as_str().unwrap().to_string();
        std::fs::set_permissions(&perm_dir, std::fs::Permissions::from_mode(0o500))?;
        let denied = expect_tool_error(
            &mut service_b,
            "debug_sandbox",
            json!({
                "action": "cleanup_orphan",
                "confirm_cleanup": true,
                "candidate_id": "perm0000001",
                "cleanup_digest": perm_digest
            }),
        )
        .await?;
        assert_eq!(
            denied["error_type"],
            json!("orphan_cleanup_failed"),
            "{denied}"
        );
        assert!(
            matches!(
                denied["reason"].as_str(),
                Some("permission_denied") | Some("cleanup_failed")
            ),
            "{denied}"
        );
        assert!(perm_dir.join(".nvim-mcp-ownership.json").exists());
        std::fs::set_permissions(&perm_dir, std::fs::Permissions::from_mode(0o700))?;
        let relisted = raw_call(
            &mut service_b,
            "debug_sandbox",
            json!({ "action": "list_orphans" }),
        )
        .await?;
        let retry_entry = relisted["data"]["orphans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["directory_name"] == json!("nvim-mcp-dbg-perm0000001"))
            .expect("relisted permission candidate")
            .clone();
        assert_eq!(retry_entry["reclaimable"], json!(true), "{retry_entry}");
        let retry_digest = retry_entry["cleanup_digest"].as_str().unwrap().to_string();
        let cleaned = raw_call(
            &mut service_b,
            "debug_sandbox",
            json!({
                "action": "cleanup_orphan",
                "confirm_cleanup": true,
                "candidate_id": "perm0000001",
                "cleanup_digest": retry_digest
            }),
        )
        .await?;
        assert_eq!(cleaned["data"]["status"], json!("cleaned"), "{cleaned}");
        assert!(!perm_dir.exists());
    }

    // The refused crafted candidates and their sentinels remain untouched.
    assert!(reused_dir.join("sentinel.txt").exists());
    assert!(corrupt_dir.join("sentinel.txt").exists());
    assert!(unknown_dir.join("sentinel.txt").exists());
    assert_eq!(
        std::fs::read_to_string(&outside_sentinel)?,
        "outside intact"
    );
    let status_b = service_b.close_stdin_and_wait().await?;
    assert!(status_b.success());
    Ok(())
}
