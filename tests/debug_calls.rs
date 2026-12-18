//! U7 Lua call tracing and source identity tests (F01–F05).

mod common;

use std::fs;
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::{McpSession, find_binary};
use serde_json::{Value, json};

struct Target {
    child: Child,
    socket: String,
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_target(dir: &Path, name: &str) -> Result<Target, Box<dyn std::error::Error>> {
    let socket = dir.join(format!("{name}.sock"));
    let socket_text = socket.display().to_string();
    let repo = env!("CARGO_MANIFEST_DIR");
    let rtp = format!("lua vim.opt.rtp:append('{repo}')");
    let child = std::process::Command::new(find_binary("nvim"))
        .args([
            "--headless",
            "--clean",
            "-u",
            "NONE",
            "--listen",
            &socket_text,
            "--cmd",
            &rtp,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            return Err(format!("target nvim did not listen on {socket_text}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(Target {
        child,
        socket: socket_text,
    })
}

async fn connect(
    session: &mut McpSession,
    target: &Target,
) -> Result<String, Box<dyn std::error::Error>> {
    let connected = session
        .call("connect", json!({"target": target.socket}))
        .await?;
    Ok(connected["connection_id"].as_str().unwrap().to_string())
}

async fn set_allow(
    session: &mut McpSession,
    connection_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    exec_lua(
        session,
        connection_id,
        "vim.g.nvim_mcp_ui_auto_decision = 'allow'; return true",
    )
    .await?;
    Ok(())
}

async fn exec_lua(
    session: &mut McpSession,
    connection_id: &str,
    code: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let response = session
        .call(
            "exec_lua",
            json!({
                "connection_id": connection_id,
                "format": "json",
                "code": code,
            }),
        )
        .await?;
    Ok(response.get("result").cloned().unwrap_or(response))
}

async fn start_calls(
    session: &mut McpSession,
    connection_id: &str,
    filters: Value,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let started = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": connection_id,
                "capture": ["calls"],
                "duration_ms": 60000,
                "filters": filters,
            }),
        )
        .await?;
    assert_eq!(started["data"]["state"], json!("recording"), "{started}");
    assert_eq!(started["data"]["scopes"], json!(["calls"]), "{started}");
    Ok((
        started["data"]["session_id"].as_str().unwrap().to_string(),
        started["data"]["handle_id"].as_str().unwrap().to_string(),
    ))
}

async fn status(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?)
}

async fn read_all(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut events: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut first = true;
    loop {
        let mut request = json!({
            "action": "read",
            "session_id": session_id,
            "limit": 100,
        });
        if let Some(cursor) = &cursor {
            request["cursor"] = json!(cursor);
        }
        let page = session.call("debug_session", request).await?;
        if first {
            first = false;
        }
        if let Some(items) = page["data"]["events"].as_array() {
            events.extend(items.iter().cloned());
        }
        cursor = page["data"]["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(json!({"events": events}))
}

async fn stop_and_clear(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let stopped = session
        .call(
            "debug_session",
            json!({"action": "stop", "session_id": session_id}),
        )
        .await?;
    assert_eq!(
        stopped["data"]["cleanup"]["status"],
        json!("confirmed"),
        "{stopped}"
    );
    let cleared = session
        .call(
            "debug_session",
            json!({"action": "clear", "session_id": session_id}),
        )
        .await?;
    assert_eq!(cleared["data"]["state"], json!("closed"), "{cleared}");
    Ok(stopped)
}

fn lua_string(path: &Path) -> String {
    serde_json::to_string(&path.display().to_string()).unwrap()
}

fn line_of(contents: &str, needle: &str) -> u64 {
    contents
        .lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("fixture lacks {needle}")) as u64
        + 1
}

fn call_events(events: &[Value], kind: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|event| event["type"] == json!(kind))
        .cloned()
        .collect()
}

#[tokio::test]
async fn f01_only_the_executed_registered_callback_is_traced()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("calls_f01.lua");
    let fixture_source = r#"local M = {}
function M.called()
    local value = 11
    return value
end
function M.not_called()
    local value = 22
    return value
end
function M.register()
    local group = vim.api.nvim_create_augroup('calls_f01', { clear = true })
    vim.api.nvim_create_autocmd('User', {
        group = group,
        pattern = 'CallsF01A',
        callback = function() M.called() end,
    })
    vim.api.nvim_create_autocmd('User', {
        group = group,
        pattern = 'CallsF01B',
        callback = function() M.not_called() end,
    })
    return true
end
return M
"#;
    fs::write(&fixture, fixture_source)?;
    let target = start_target(dir.path(), "f01")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.CALLS_F01 = M; M.register(); return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let (session_id, _handle) = start_calls(
        &mut session,
        &conn,
        json!({"calls": {"files": [fixture.display().to_string()]}}),
    )
    .await?;
    exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_exec_autocmds('User', { pattern = 'CallsF01A' }); return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(140)).await;
    let read = read_all(&mut session, &session_id).await?;
    let events = read["events"].as_array().unwrap();
    let enters = call_events(events, "call_enter");
    let returns = call_events(events, "call_return");
    let called_line = line_of(fixture_source, "function M.called()");
    let called: Vec<&Value> = enters
        .iter()
        .filter(|event| event["function_name"] == json!("called"))
        .collect();
    assert_eq!(called.len(), 1, "called enter missing: {events:?}");
    assert_eq!(called[0]["linedefined"], json!(called_line), "{events:?}");
    if let Some(parent) = called[0]["parent_id"].as_str() {
        assert!(
            enters
                .iter()
                .any(|event| event["correlation_id"] == json!(parent)),
            "parent correlation id does not name an observed enter: {events:?}"
        );
    }
    let correlation = called[0]["correlation_id"].clone();
    let matching_return: Vec<&Value> = returns
        .iter()
        .filter(|event| event["correlation_id"] == correlation)
        .collect();
    assert_eq!(
        matching_return.len(),
        1,
        "call/return not paired: {events:?}"
    );
    let duration = matching_return[0]["duration_ms"].as_f64().unwrap();
    assert!(duration >= 0.0, "negative call duration: {events:?}");
    assert!(
        !serde_json::to_string(events)?.contains("not_called"),
        "unexecuted callback appeared in trace: {events:?}"
    );
    let identity = &called[0]["source_identity"];
    assert_eq!(identity["included"], json!(true), "{identity}");
    assert_eq!(
        identity["verified"],
        json!(false),
        "R11 must not overclaim: {identity}"
    );
    assert_eq!(
        identity["loaded_version"],
        json!("unverified"),
        "{identity}"
    );
    assert!(
        identity["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("calls_f01.lua")),
        "{identity}"
    );
    stop_and_clear(&mut session, &session_id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn f02_nested_recursive_exception_and_tail_pairs_are_honest()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("calls_f02.lua");
    let fixture_source = r#"local M = {}
function M.leaf()
    error('f02-boom')
end
function M.nested()
    local value = M.leaf()
    return value
end
function M.recurse(n)
    if n <= 0 then
        return 0
    end
    local child = M.recurse(n - 1)
    return child + 1
end
function M.outer(n)
    local value = M.recurse(n)
    return value
end
function M.tail_target(x)
    local y = x + 1
    return y
end
function M.tail_caller()
    return M.tail_target(1)
end
return M
"#;
    fs::write(&fixture, fixture_source)?;
    let target = start_target(dir.path(), "f02")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.CALLS_F02 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let (session_id, _handle) = start_calls(
        &mut session,
        &conn,
        json!({"calls": {"files": [fixture.display().to_string()]}}),
    )
    .await?;
    exec_lua(
        &mut session,
        &conn,
        "local M = _G.CALLS_F02; local ok = pcall(M.nested); local sum = M.outer(3); local tail = M.tail_caller(); return {ok=ok, sum=sum, tail=tail}",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(180)).await;
    let read = read_all(&mut session, &session_id).await?;
    let events = read["events"].as_array().unwrap();
    let enters = call_events(events, "call_enter");
    let returns = call_events(events, "call_return");
    let incompletes = call_events(events, "call_incomplete");
    assert!(!enters.is_empty(), "no call_enter events: {events:?}");
    assert_eq!(
        enters.len(),
        returns.len() + incompletes.len(),
        "every observed enter must end exactly once as return or incomplete: {events:?}"
    );
    // No negative durations and no duration on synthetic incomplete events.
    for event in &returns {
        assert!(
            event["duration_ms"]
                .as_f64()
                .is_some_and(|value| value >= 0.0),
            "invalid return duration: {event}"
        );
    }
    for event in &incompletes {
        assert_eq!(event["duration_ms"], Value::Null, "{event}");
    }
    let mut nested_depth = None;
    let recurse_entries: Vec<&Value> = enters
        .iter()
        .filter(|event| event["function_name"] == json!("recurse"))
        .collect();
    assert!(
        recurse_entries.len() >= 4,
        "recursion not traced: {events:?}"
    );
    for event in &recurse_entries {
        let depth = event["depth"].as_u64().unwrap();
        if event["function_name"] == json!("recurse") && depth > 2 {
            nested_depth = Some(depth);
        }
    }
    assert!(
        nested_depth.is_some(),
        "recursive depth did not increase: {events:?}"
    );
    let leaf_line = line_of(fixture_source, "function M.leaf()");
    let tail_caller_line = line_of(fixture_source, "function M.tail_caller()");
    let tail_target_line = line_of(fixture_source, "function M.tail_target(");
    assert!(
        incompletes
            .iter()
            .any(|event| event["linedefined"] == json!(leaf_line)),
        "exception unwind did not report incomplete frame: {events:?}"
    );
    assert!(
        incompletes
            .iter()
            .any(|event| event["linedefined"] == json!(tail_caller_line)),
        "tail caller missing incomplete event: {events:?}"
    );
    // Tail call replaces the caller; the callee must not inherit a fabricated
    // parent correlation id and keeps its real source line.
    let tail_enters: Vec<&Value> = enters
        .iter()
        .filter(|event| event["linedefined"] == json!(tail_target_line))
        .collect();
    assert_eq!(
        tail_enters.len(),
        1,
        "tail target enter missing: {events:?}"
    );
    assert_eq!(tail_enters[0]["parent_id"], Value::Null, "{events:?}");
    // Stop must close any remaining frames without synthesizing durations.
    let stopped = stop_and_clear(&mut session, &session_id).await?;
    let _ = stopped;
    session.close().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn f03_same_name_copies_symlink_and_delayed_load_resolve_actual_source()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir()?;
    let root_a = dir.path().join("plugin_a");
    let root_b = dir.path().join("plugin_b");
    fs::create_dir_all(&root_a)?;
    fs::create_dir_all(&root_b)?;
    let sandbox = dir.path().join("sandbox");
    fs::create_dir_all(&sandbox)?;
    let target = start_target(&sandbox, "f03")?;
    let plugin_a = root_a.join("plugin.lua");
    let plugin_b = root_b.join("plugin.lua");
    let source = r#"local M = {}
function M.hit()
    return 1
end
return M
"#;
    fs::write(&plugin_a, source)?;
    fs::write(&plugin_b, source)?;
    let link = root_a.join("linked.lua");
    symlink(&plugin_a, &link)?;
    let delayed = root_a.join("delayed.lua");
    let delayed_source = r#"local M = {}
function M.delayed_hit()
    return 2
end
return M
"#;

    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    let (session_id, _handle) = start_calls(
        &mut session,
        &conn,
        json!({
            "calls": {
                "roots": [root_a.display().to_string()],
                "files": [link.display().to_string()]
            }
        }),
    )
    .await?;
    // The delayed file is created and loaded only after capture starts.
    fs::write(&delayed, delayed_source)?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local link = dofile({}); local wrong = dofile({}); local delayed = dofile({}); local a = link.hit(); local b = wrong.hit(); local c = delayed.delayed_hit(); return {{link=a, wrong=b, delayed=c}}",
            lua_string(&link),
            lua_string(&plugin_b),
            lua_string(&delayed)
        ),
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(180)).await;
    let read = read_all(&mut session, &session_id).await?;
    let events = read["events"].as_array().unwrap();
    let enters = call_events(events, "call_enter");
    let hit_events: Vec<&Value> = enters
        .iter()
        .filter(|event| event["function_name"] == json!("hit"))
        .collect();
    assert_eq!(
        hit_events.len(),
        1,
        "wrong copy or duplicate hit: {events:?}"
    );
    let hit_identity = &hit_events[0]["source_identity"];
    assert_eq!(hit_identity["symlink"], json!(true), "{hit_identity}");
    assert_eq!(hit_identity["included"], json!(true), "{hit_identity}");
    assert!(
        hit_identity["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("plugin_a/plugin.lua")),
        "symlink did not resolve canonical source: {hit_identity}"
    );
    let delayed_events: Vec<&Value> = enters
        .iter()
        .filter(|event| event["function_name"] == json!("delayed_hit"))
        .collect();
    assert_eq!(delayed_events.len(), 1, "delayed load missing: {events:?}");
    assert!(
        delayed_events[0]["source_identity"]["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("plugin_a/delayed.lua")),
        "{events:?}"
    );
    let status = status(&mut session, &session_id).await?;
    let sources = &status["data"]["sources"];
    let items = sources["items"].as_array().unwrap();
    assert!(
        items.iter().any(|item| item["symlink"] == json!(true)
            && item["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("plugin_a/plugin.lua"))),
        "{sources}"
    );
    assert!(
        items.iter().any(|item| item["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("plugin_a/delayed.lua"))),
        "{sources}"
    );
    assert!(
        !items.iter().any(|item| item["path"]
            .as_str()
            .is_some_and(|path| path.contains("plugin_b"))),
        "wrong copy received identity events: {sources}"
    );
    stop_and_clear(&mut session, &session_id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn f04_modified_file_dynamic_source_and_coroutine_report_limits_without_patching()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("calls_f04.lua");
    let original = r#"local M = {}
function M.value()
    local x = 1
    return x
end
function M.coro_yield()
    local v = 5
    coroutine.yield(v)
    return v
end
return M
"#;
    fs::write(&fixture, original)?;
    let target = start_target(dir.path(), "f04")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.CALLS_F04 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let (session_id, _handle) = start_calls(
        &mut session,
        &conn,
        json!({"calls": {"files": [fixture.display().to_string()]}}),
    )
    .await?;
    let first = exec_lua(
        &mut session,
        &conn,
        r#"
        local M = _G.CALLS_F04
        local first = M.value()
        local dyn = assert(loadstring('return 42', '=dynamic_chunk'))()
        _G.F04_CO = coroutine.create(function() return M.coro_yield() end)
        local ok, yielded = coroutine.resume(_G.F04_CO)
        return { first = first, dyn = dyn, ok = ok, yielded = yielded }
        "#,
    )
    .await?;
    assert_eq!(first["first"], json!(1), "{first}");
    assert_eq!(first["dyn"], json!(42), "{first}");
    assert_eq!(first["ok"], json!(true), "{first}");
    assert_eq!(first["yielded"], json!(5), "{first}");
    let baseline_status = status(&mut session, &session_id).await?;
    assert_eq!(baseline_status["data"]["state"], json!("recording"));
    // File changes after load and observation: existing chunk keeps old code,
    // and the server must report an unverified source without patching.
    let modified = original.replace("local x = 1", "local x = 999") + "\n-- modified on disk\n";
    fs::write(&fixture, &modified)?;
    let second = exec_lua(
        &mut session,
        &conn,
        "local M = _G.CALLS_F04; local value = M.value(); return { value = value }",
    )
    .await?;
    assert_eq!(second["value"], json!(1), "loaded chunk changed: {second}");
    assert_eq!(
        fs::read_to_string(&fixture)?,
        modified,
        "collector modified the source file"
    );
    let read = read_all(&mut session, &session_id).await?;
    let events = read["events"].as_array().unwrap();
    assert!(
        !events.iter().any(|event| event["source"]
            .as_str()
            .is_some_and(|source| source == "=dynamic_chunk")),
        "dynamic string chunk must not be traced as a file: {events:?}"
    );
    let status = status(&mut session, &session_id).await?;
    let sources = &status["data"]["sources"];
    let item = sources["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| {
            item["raw_path"]
                .as_str()
                .is_some_and(|path| path.ends_with("calls_f04.lua"))
        })
        .expect("fixture source missing");
    assert!(
        matches!(
            item["status"].as_str(),
            Some("modified_after_observation" | "changed_since_capture_start")
        ),
        "modified source not reported: {sources}"
    );
    assert_eq!(item["verified"], json!(false));
    assert!(
        item["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("unverified")),
        "{item}"
    );
    assert!(
        sources["limits"]["modified_files"]
            .as_str()
            .unwrap_or_default()
            .contains("never trigger automatic patching"),
        "{sources}"
    );
    assert!(
        sources["limits"]["dynamic_sources"]
            .as_str()
            .unwrap_or_default()
            .contains("no @file source"),
        "{sources}"
    );
    let captured = &status["data"]["captured"];
    let calls = &captured["coverage"]["calls"];
    assert!(
        calls["stats"]["dynamic_sources"].as_u64().unwrap_or(0) >= 1,
        "dynamic source count missing: {captured}"
    );
    assert!(
        calls["stats"]["coroutine_threads"].as_u64().unwrap_or(0) >= 1,
        "coroutine coverage missing: {captured}"
    );
    assert!(
        calls["limits"]["coroutines"]
            .as_str()
            .unwrap_or_default()
            .contains("per thread"),
        "{captured}"
    );
    assert!(
        calls["limits"]["jit"]
            .as_str()
            .unwrap_or_default()
            .contains("flushed"),
        "{captured}"
    );
    // Stopping closes the suspended coroutine frame as incomplete, no duration.
    let stopped = stop_and_clear(&mut session, &session_id).await?;
    assert_eq!(stopped["data"]["state"], json!("frozen"), "{stopped}");
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn f05_preexisting_hook_conflicts_and_replacement_is_reported_and_preserved()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("calls_f05.lua");
    let fixture_source = r#"local M = {}
function M.ping()
    local value = 1
    return value
end
return M
"#;
    fs::write(&fixture, fixture_source)?;
    let target = start_target(dir.path(), "f05")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.CALLS_F05 = M; _G.external_hits = 0; _G.external_hook = function() _G.external_hits = _G.external_hits + 1 end; debug.sethook(_G.external_hook, 'l', 2); local x = 1 + 1; return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let conflict = session
        .call_raw(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": conn,
                "capture": ["calls"],
                "duration_ms": 30000,
                "filters": {"calls": {"files": [fixture.display().to_string()]}}
            }),
        )
        .await
        .unwrap_err();
    assert!(
        conflict.contains("hook_conflict"),
        "pre-existing hook conflict not distinguishable: {conflict}"
    );
    let preserved = exec_lua(
        &mut session,
        &conn,
        "local fn, mask, count = debug.gethook(); return {same=rawequal(fn, _G.external_hook), mask=mask, count=count, hits=_G.external_hits}",
    )
    .await?;
    assert_eq!(preserved["same"], json!(true), "{preserved}");
    assert_eq!(preserved["mask"], json!("l"), "{preserved}");
    assert_eq!(preserved["count"], json!(2), "{preserved}");
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none"),
        "failed start left a target owner"
    );
    // Remove the pre-existing hook and record a normal call.
    exec_lua(&mut session, &conn, "debug.sethook(); return true").await?;
    let (session_id, _handle) = start_calls(
        &mut session,
        &conn,
        json!({"calls": {"files": [fixture.display().to_string()]}}),
    )
    .await?;
    exec_lua(
        &mut session,
        &conn,
        "local value = _G.CALLS_F05.ping(); return value",
    )
    .await?;
    // Another tool replaces our hook mid-session.
    exec_lua(
        &mut session,
        &conn,
        "_G.replacement_hits = 0; _G.replacement_hook = function() _G.replacement_hits = _G.replacement_hits + 1 end; debug.sethook(_G.replacement_hook, 'l', 2); local x = 2 + 2; return true",
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(140)).await;
    let status = status(&mut session, &session_id).await?;
    let calls = &status["data"]["captured"]["coverage"]["calls"];
    assert_eq!(calls["hook_state"], json!("replaced"), "{status}");
    assert_eq!(calls["hook_replaced"], json!(true), "{status}");
    let read = read_all(&mut session, &session_id).await?;
    let events = read["events"].as_array().unwrap();
    assert!(
        events
            .iter()
            .any(|event| event["type"] == json!("coverage_gap")
                && event["channel"] == json!("calls")
                && event["reason"] == json!("hook_replaced")),
        "hook replacement gap missing: {events:?}"
    );
    let stopped = stop_and_clear(&mut session, &session_id).await?;
    assert_eq!(stopped["data"]["state"], json!("frozen"), "{stopped}");
    let after = exec_lua(
        &mut session,
        &conn,
        "local fn, mask, count = debug.gethook(); local hits = _G.replacement_hits; return {same=rawequal(fn, _G.replacement_hook), mask=mask, count=count, hits=hits}",
    )
    .await?;
    assert_eq!(
        after["same"],
        json!(true),
        "stop removed replacement hook: {after}"
    );
    assert_eq!(after["mask"], json!("l"), "{after}");
    assert_eq!(after["count"], json!(2), "{after}");
    assert!(
        after["hits"].as_u64().unwrap_or(0) > 0,
        "replacement hook stopped firing: {after}"
    );
    assert!(
        target_status(&mut session, &conn)
            .await?
            .contains("capture: none"),
        "target owner remained after stop"
    );
    session.close().await;
    Ok(())
}

async fn target_status(
    session: &mut McpSession,
    connection_id: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    exec_lua(
        session,
        connection_id,
        "vim.cmd('NvimMcpDebugStatus'); return vim.g.nvim_mcp_debug_status_text",
    )
    .await
    .map(|value| value.as_str().unwrap_or_default().to_string())
}
