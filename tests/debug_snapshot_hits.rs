//! U8 non-blocking breakpoint and frozen stack snapshot tests (B01–B06).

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

async fn start_variables(
    session: &mut McpSession,
    connection_id: &str,
    files: &[&Path],
    names: &[&str],
) -> Result<String, Box<dyn std::error::Error>> {
    let file_values: Vec<String> = files
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let name_values: Vec<String> = names.iter().map(|name| name.to_string()).collect();
    let started = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": connection_id,
                "capture": ["variables"],
                "duration_ms": 60000,
                "filters": {"variables": {"files": file_values, "names": name_values}}
            }),
        )
        .await?;
    assert_eq!(started["data"]["state"], json!("recording"), "{started}");
    assert_eq!(started["data"]["scopes"], json!(["variables"]), "{started}");
    Ok(started["data"]["session_id"].as_str().unwrap().to_string())
}

async fn set_breakpoint(
    session: &mut McpSession,
    session_id: &str,
    file: &Path,
    line: u64,
    fields: Option<Vec<&str>>,
    max_hits: Option<u64>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut request = json!({
        "action": "set",
        "session_id": session_id,
        "file": file.display().to_string(),
        "line": line,
    });
    if let Some(fields) = fields {
        request["fields"] = json!(fields);
    }
    if let Some(max_hits) = max_hits {
        request["max_hits"] = json!(max_hits);
    }
    session.call("debug_breakpoint", request).await
}

async fn list_breakpoints(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    session
        .call(
            "debug_breakpoint",
            json!({"action": "list", "session_id": session_id}),
        )
        .await
}

async fn remove_breakpoint(
    session: &mut McpSession,
    session_id: &str,
    breakpoint_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    session
        .call(
            "debug_breakpoint",
            json!({"action": "remove", "session_id": session_id, "breakpoint_id": breakpoint_id}),
        )
        .await
}

async fn clear_breakpoints(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    session
        .call(
            "debug_breakpoint",
            json!({"action": "clear", "session_id": session_id}),
        )
        .await
}

async fn wait_for_hit(
    session: &mut McpSession,
    session_id: &str,
    after: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let waited = session
        .call(
            "debug_session",
            json!({
                "action": "wait",
                "session_id": session_id,
                "after": after,
                "until": ["hit"],
                "timeout_ms": 3000
            }),
        )
        .await?;
    assert_eq!(waited["data"]["matched"], json!(true), "{waited}");
    Ok(waited["data"]["event"].clone())
}

async fn stack_call(
    session: &mut McpSession,
    request: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    session.call("debug_stack", request).await
}

async fn stack_call_raw(
    session: &mut McpSession,
    request: Value,
) -> Result<String, Box<dyn std::error::Error>> {
    Ok(session.call_raw("debug_stack", request).await.unwrap_err())
}

async fn read_all(
    session: &mut McpSession,
    session_id: &str,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut events = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut request = json!({"action": "read", "session_id": session_id, "limit": 100});
        if let Some(cursor) = &cursor {
            request["cursor"] = json!(cursor);
        }
        let page = session.call("debug_session", request).await?;
        if let Some(items) = page["data"]["events"].as_array() {
            events.extend(items.iter().cloned());
        }
        cursor = page["data"]["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(events)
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

fn value_field<'a>(item: &'a Value, name: &str) -> Option<&'a Value> {
    if item["name"] == json!(name) {
        Some(&item["value"])
    } else {
        None
    }
}

fn table_entry<'a>(table: &'a Value, key: &str) -> Option<&'a Value> {
    table["entries"].as_array()?.iter().find_map(|entry| {
        let key_value = entry["key"].as_object()?;
        if key_value.get("value").and_then(Value::as_str) == Some(key) {
            Some(&entry["value"])
        } else {
            None
        }
    })
}

#[tokio::test]
async fn b01_hit_snapshot_copies_locals_and_upvalues_before_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("b01.lua");
    let source = r#"local M = {}
local config = { width = 0, label = "known-config" }
function M.open(width)
    local state = { width = width, nested = { value = 7 } }
    local marker = state.width -- b01-hit-line
    state.width = 999
    config.width = 999
    _G.B01_STATE = state
    _G.B01_CONFIG = config
    return marker
end
return M
"#;
    fs::write(&fixture, source)?;
    let hit_line = line_of(source, "b01-hit-line");
    let target = start_target(dir.path(), "b01")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.B01 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let session_id = start_variables(
        &mut session,
        &conn,
        &[&fixture],
        &["width", "state", "config", "nested", "label"],
    )
    .await?;
    let set = set_breakpoint(&mut session, &session_id, &fixture, hit_line, None, None).await?;
    assert_eq!(set["data"]["state"], json!("pending"), "{set}");
    let breakpoint_id = set["data"]["breakpoint_id"].as_str().unwrap().to_string();
    let listed = list_breakpoints(&mut session, &session_id).await?;
    assert_eq!(
        listed["data"]["breakpoints"][0]["state"],
        json!("pending"),
        "{listed}"
    );

    let call_result = exec_lua(&mut session, &conn, "return _G.B01.open(0)").await?;
    assert_eq!(
        call_result,
        json!(0),
        "open returned unexpected marker: {call_result}"
    );
    // The original tables were mutated immediately after the hit line.
    let mutated = exec_lua(
        &mut session,
        &conn,
        "return { state = _G.B01_STATE.width, config = _G.B01_CONFIG.width }",
    )
    .await?;
    assert_eq!(mutated["state"], json!(999), "{mutated}");
    assert_eq!(mutated["config"], json!(999), "{mutated}");

    let hit = wait_for_hit(&mut session, &session_id, 0).await?;
    let hit_id = hit["hit_id"].as_str().unwrap().to_string();
    assert_eq!(hit["breakpoint_id"], json!(breakpoint_id), "{hit}");
    assert_eq!(hit["line"], json!(hit_line), "{hit}");
    let self_preserved = exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'EDIT-AFTER-HIT'}); return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]",
    )
    .await?;
    assert_eq!(self_preserved, json!("EDIT-AFTER-HIT"));

    let frames = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session_id, "hit_id": hit_id}),
    )
    .await?;
    let frame_list = frames["data"]["frames"].as_array().unwrap();
    assert!(!frame_list.is_empty(), "{frames}");
    assert_eq!(
        frame_list[0]["linedefined"],
        json!(line_of(source, "function M.open(width)")),
        "{frames}"
    );
    let frame_id = frame_list[0]["frame_id"].as_str().unwrap().to_string();
    let scopes = stack_call(
        &mut session,
        json!({
            "action": "scopes",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": frame_id
        }),
    )
    .await?;
    let scope_list = scopes["data"]["scopes"].as_array().unwrap();
    let locals_ref = scope_list
        .iter()
        .find(|scope| scope["name"] == json!("locals"))
        .and_then(|scope| scope["ref"].as_str())
        .expect("locals ref");
    let upvalues_ref = scope_list
        .iter()
        .find(|scope| scope["name"] == json!("upvalues"))
        .and_then(|scope| scope["ref"].as_str())
        .expect("upvalues ref");
    let locals = stack_call(
        &mut session,
        json!({
            "action": "variables",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": frame_id,
            "ref": locals_ref
        }),
    )
    .await?;
    let local_items = locals["data"]["variables"].as_array().unwrap();
    let width = local_items
        .iter()
        .find_map(|item| value_field(item, "width"))
        .expect("local width");
    assert_eq!(width["kind"], json!("number"), "{width}");
    assert_eq!(
        width["value"],
        json!(0),
        "width was not frozen at hit: {width}"
    );
    let state = local_items
        .iter()
        .find_map(|item| value_field(item, "state"))
        .expect("local state");
    assert_eq!(state["kind"], json!("table"), "{state}");
    assert_eq!(
        table_entry(state, "width").map(|value| value["value"].clone()),
        Some(json!(0)),
        "state table was not copied before mutation: {state}"
    );
    let upvalues = stack_call(
        &mut session,
        json!({
            "action": "variables",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": frame_id,
            "ref": upvalues_ref
        }),
    )
    .await?;
    let upvalue_items = upvalues["data"]["variables"].as_array().unwrap();
    let config = upvalue_items
        .iter()
        .find_map(|item| value_field(item, "config"))
        .expect("upvalue config");
    assert_eq!(
        table_entry(config, "width").map(|value| value["value"].clone()),
        Some(json!(0)),
        "upvalue config was not frozen at hit: {config}"
    );
    assert_eq!(
        table_entry(config, "label").map(|value| value["value"].clone()),
        Some(json!("known-config")),
        "{config}"
    );
    // No Agent call was needed to resume; the target is editable and the
    // breakpoint auto-completed after its default single hit.
    let listed = list_breakpoints(&mut session, &session_id).await?;
    let bp = &listed["data"]["breakpoints"][0];
    assert_eq!(bp["state"], json!("completed"), "{listed}");
    assert_eq!(bp["hit_count"], json!(1), "{listed}");
    assert_eq!(bp["active"], json!(false), "{listed}");
    stop_and_clear(&mut session, &session_id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b02_hit_limits_auto_removal_and_explicit_delete_are_exact()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("b02.lua");
    let source = r#"local M = {}
function M.tick(n)
    local value = n + 1 -- b02-hit-line
    return value
end
return M
"#;
    fs::write(&fixture, source)?;
    let hit_line = line_of(source, "b02-hit-line");
    let target = start_target(dir.path(), "b02")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.B02 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let session_id = start_variables(&mut session, &conn, &[&fixture], &["value", "n"]).await?;
    let set = set_breakpoint(&mut session, &session_id, &fixture, hit_line, None, Some(3)).await?;
    let bp_id = set["data"]["breakpoint_id"].as_str().unwrap().to_string();
    assert_eq!(set["data"]["max_hits"], json!(3), "{set}");
    let result = exec_lua(
        &mut session,
        &conn,
        "local total = 0; for i = 1, 5 do total = total + _G.B02.tick(i) end; return total",
    )
    .await?;
    assert_eq!(result, json!(20), "{result}");
    let events = read_all(&mut session, &session_id).await?;
    let hits: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == json!("hit") && event["breakpoint_id"] == json!(bp_id))
        .collect();
    assert_eq!(
        hits.len(),
        3,
        "max_hits=3 must produce exactly 3 hits: {events:?}"
    );
    let hit_counts: Vec<u64> = hits
        .iter()
        .map(|hit| hit["hit_count"].as_u64().unwrap())
        .collect();
    assert_eq!(hit_counts, vec![1, 2, 3], "{hits:?}");
    let listed = list_breakpoints(&mut session, &session_id).await?;
    let bp = listed["data"]["breakpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|bp| bp["breakpoint_id"] == json!(bp_id))
        .expect("completed breakpoint missing from list");
    assert_eq!(bp["state"], json!("completed"), "{listed}");
    assert_eq!(bp["hit_count"], json!(3), "{listed}");
    assert_eq!(bp["active"], json!(false), "{listed}");
    // The retained snapshots are readable after the breakpoint completed.
    let latest_hit = hits.last().unwrap()["hit_id"].as_str().unwrap().to_string();
    let stack = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session_id, "hit_id": latest_hit}),
    )
    .await?;
    assert_eq!(
        stack["data"]["hit_count"],
        json!(3),
        "latest hit snapshot is missing: {stack}"
    );

    // Explicit delete stops future hits and removes the breakpoint.
    let set2 = set_breakpoint(&mut session, &session_id, &fixture, hit_line, None, Some(5)).await?;
    let bp2 = set2["data"]["breakpoint_id"].as_str().unwrap().to_string();
    exec_lua(&mut session, &conn, "return _G.B02.tick(1)").await?;
    let events = read_all(&mut session, &session_id).await?;
    let hits2_before = events
        .iter()
        .filter(|event| event["type"] == json!("hit") && event["breakpoint_id"] == json!(bp2))
        .count();
    assert_eq!(hits2_before, 1, "{events:?}");
    let removed = remove_breakpoint(&mut session, &session_id, &bp2).await?;
    assert_eq!(removed["data"]["removed"], json!(true), "{removed}");
    exec_lua(
        &mut session,
        &conn,
        "for i = 1, 3 do _G.B02.tick(i) end; return true",
    )
    .await?;
    let events = read_all(&mut session, &session_id).await?;
    let hits2_after = events
        .iter()
        .filter(|event| event["type"] == json!("hit") && event["breakpoint_id"] == json!(bp2))
        .count();
    assert_eq!(hits2_after, 1, "deleted breakpoint fired again: {events:?}");
    let listed = list_breakpoints(&mut session, &session_id).await?;
    assert!(
        !listed["data"]["breakpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|bp| bp["breakpoint_id"] == json!(bp2)),
        "deleted breakpoint remained listed: {listed}"
    );
    let cleared = clear_breakpoints(&mut session, &session_id).await?;
    assert!(
        cleared["data"]["cleared"].as_u64().unwrap_or(0) >= 1,
        "{cleared}"
    );
    let listed = list_breakpoints(&mut session, &session_id).await?;
    assert_eq!(listed["data"]["count"], json!(0), "{listed}");
    stop_and_clear(&mut session, &session_id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b03_cyclic_repeated_nil_userdata_long_and_metamethod_values_are_distinct()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("b03.lua");
    let source = r#"local M = {}
local ud = vim.uv.new_timer()
local config = { width = 0 }
local function inner(a, b, cyc, long, nil_value, mt, same)
    local same = 2
    local marker = config.width -- b03-hit-line
    return marker
end
function M.weird()
    _G.META_HITS = 0
    local a = { value = 5 }
    local b = a
    local cyc = {}
    cyc.self = cyc
    local long = string.rep("x", 1000)
    local nil_value = nil
    local mt = setmetatable({ value = 5 }, {
        __index = function() _G.META_HITS = _G.META_HITS + 1; return 99 end,
        __tostring = function() _G.META_HITS = _G.META_HITS + 1; return "meta" end,
        __len = function() _G.META_HITS = _G.META_HITS + 1; return 0 end,
        __pairs = function() _G.META_HITS = _G.META_HITS + 1; return function() end end,
    })
    local local_ud = ud
    local same = 1
    inner(a, b, cyc, long, nil_value, mt, same)
    return _G.META_HITS
end
return M
"#;
    fs::write(&fixture, source)?;
    let hit_line = line_of(source, "b03-hit-line");
    let inner_line = line_of(source, "local function inner");
    let weird_line = line_of(source, "function M.weird()");
    let target = start_target(dir.path(), "b03")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.B03 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let session_id = start_variables(
        &mut session,
        &conn,
        &[&fixture],
        &[
            "a",
            "b",
            "cyc",
            "long",
            "nil_value",
            "mt",
            "same",
            "local_ud",
            "config",
            "marker",
        ],
    )
    .await?;
    set_breakpoint(&mut session, &session_id, &fixture, hit_line, None, None).await?;
    let meta_hits = exec_lua(&mut session, &conn, "return _G.B03.weird()").await?;
    assert_eq!(
        meta_hits,
        json!(0),
        "metamethod ran during target execution: {meta_hits}"
    );
    let hit = wait_for_hit(&mut session, &session_id, 0).await?;
    let hit_id = hit["hit_id"].as_str().unwrap().to_string();
    let frames = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session_id, "hit_id": hit_id}),
    )
    .await?;
    let frame_list = frames["data"]["frames"].as_array().unwrap();
    assert!(frame_list.len() >= 2, "nested frames missing: {frames}");
    let inner_frame = frame_list
        .iter()
        .find(|frame| frame["linedefined"] == json!(inner_line))
        .expect("inner frame missing");
    let inner_frame_id = inner_frame["frame_id"].as_str().unwrap().to_string();
    let weird_frame = frame_list
        .iter()
        .find(|frame| frame["linedefined"] == json!(weird_line))
        .expect("weird frame missing");
    let weird_frame_id = weird_frame["frame_id"].as_str().unwrap().to_string();

    let inner_scopes = stack_call(
        &mut session,
        json!({
            "action": "scopes",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": inner_frame_id
        }),
    )
    .await?;
    let inner_locals_ref = inner_scopes["data"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == json!("locals"))
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let inner_upvalues_ref = inner_scopes["data"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == json!("upvalues"))
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let inner_vars = stack_call(
        &mut session,
        json!({
            "action": "variables",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": inner_frame_id,
            "ref": inner_locals_ref
        }),
    )
    .await?;
    let inner_items = inner_vars["data"]["variables"].as_array().unwrap();
    let long = inner_items
        .iter()
        .find_map(|item| value_field(item, "long"))
        .expect("long local missing");
    assert_eq!(long["kind"], json!("string"), "{long}");
    assert_eq!(long["length"], json!(1000), "{long}");
    assert_eq!(long["truncated"], json!(true), "{long}");
    let nil_value = inner_items
        .iter()
        .find_map(|item| value_field(item, "nil_value"))
        .expect("nil local missing");
    assert_eq!(nil_value["kind"], json!("nil"), "{nil_value}");
    let cyc = inner_items
        .iter()
        .find_map(|item| value_field(item, "cyc"))
        .expect("cyclic table missing");
    assert_eq!(cyc["kind"], json!("table"), "{cyc}");
    let self_entry = table_entry(cyc, "self").expect("cyclic self entry missing");
    assert_eq!(self_entry["kind"], json!("table"), "{cyc}");
    assert_eq!(self_entry["cycle"], json!(true), "{cyc}");
    let a = inner_items
        .iter()
        .find_map(|item| value_field(item, "a"))
        .expect("table a missing");
    let b = inner_items
        .iter()
        .find_map(|item| value_field(item, "b"))
        .expect("table b missing");
    assert_eq!(a["kind"], json!("table"), "{a}");
    assert_eq!(table_entry(a, "value").unwrap()["value"], json!(5), "{a}");
    assert_eq!(b["kind"], json!("table"), "{b}");
    assert_eq!(
        b["repeated"],
        json!(true),
        "repeated reference not marked: {b}"
    );
    let upvalues = stack_call(
        &mut session,
        json!({
            "action": "variables",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": inner_frame_id,
            "ref": inner_upvalues_ref
        }),
    )
    .await?;
    let mut all_inner = inner_vars["data"]["variables"].as_array().unwrap().clone();
    all_inner.extend(
        upvalues["data"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .cloned(),
    );
    let mt = all_inner
        .iter()
        .find_map(|item| value_field(item, "mt"))
        .expect("metatable value missing");
    assert_eq!(mt["kind"], json!("table"), "{mt}");
    assert_eq!(table_entry(mt, "value").unwrap()["value"], json!(5), "{mt}");

    let weird_scopes = stack_call(
        &mut session,
        json!({
            "action": "scopes",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": weird_frame_id
        }),
    )
    .await?;
    let weird_locals_ref = weird_scopes["data"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == json!("locals"))
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let weird_vars = stack_call(
        &mut session,
        json!({
            "action": "variables",
            "session_id": session_id,
            "hit_id": hit_id,
            "frame_id": weird_frame_id,
            "ref": weird_locals_ref
        }),
    )
    .await?;
    let weird_items = weird_vars["data"]["variables"].as_array().unwrap();
    let local_ud = weird_items
        .iter()
        .find_map(|item| value_field(item, "local_ud"))
        .expect("userdata local missing");
    assert_eq!(local_ud["kind"], json!("userdata"), "{local_ud}");
    assert_eq!(local_ud["metatable_invoked"], json!(false), "{local_ud}");
    // Same-name locals in two different frozen frames stay attached to their
    // own frame refs and values.
    let inner_sames: Vec<i64> = inner_items
        .iter()
        .filter(|item| item["name"] == json!("same"))
        .filter_map(|item| item["value"]["value"].as_i64())
        .collect();
    let weird_sames: Vec<i64> = weird_items
        .iter()
        .filter(|item| item["name"] == json!("same"))
        .filter_map(|item| item["value"]["value"].as_i64())
        .collect();
    assert!(
        inner_sames.contains(&2),
        "inner same missing: {inner_items:?}"
    );
    assert!(
        weird_sames.contains(&1),
        "weird same missing: {weird_items:?}"
    );
    assert_ne!(inner_locals_ref, weird_locals_ref);
    // Reading frozen values must not run any metatable callback.
    let meta_after = exec_lua(&mut session, &conn, "return _G.META_HITS").await?;
    assert_eq!(meta_after, json!(0), "stack read invoked a metamethod");
    stop_and_clear(&mut session, &session_id).await?;
    session.close().await;
    Ok(())
}

async fn breakpoint_error(
    session: &mut McpSession,
    session_id: &str,
    file: &Path,
    line: u64,
    fields: Option<Vec<&str>>,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut request = json!({
        "action": "set",
        "session_id": session_id,
        "file": file.display().to_string(),
        "line": line,
    });
    if let Some(fields) = fields {
        request["fields"] = json!(fields);
    }
    Ok(session
        .call_raw("debug_breakpoint", request)
        .await
        .unwrap_err())
}

#[tokio::test]
async fn b04_invalid_line_scope_change_and_hook_conflict_are_distinct()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("b04.lua");
    let source = r#"local M = {}
function M.target(x)
    local value = x
    return value -- b04-exec-line
end
return M
"#;
    fs::write(&fixture, source)?;
    let function_line = line_of(source, "function M.target(x)");
    let exec_line = line_of(source, "b04-exec-line");
    let other = dir.path().join("other.lua");
    fs::write(
        &other,
        "local M = {}\nfunction M.other() return 1 end\nreturn M\n",
    )?;
    let target = start_target(dir.path(), "b04")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.B04 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;

    let session_id = start_variables(&mut session, &conn, &[&fixture], &["value", "x"]).await?;
    let non_exec =
        breakpoint_error(&mut session, &session_id, &fixture, function_line, None).await?;
    assert!(non_exec.contains("non_executable_line"), "{non_exec}");
    let out_of_range = breakpoint_error(&mut session, &session_id, &fixture, 99999, None).await?;
    assert!(out_of_range.contains("line_out_of_range"), "{out_of_range}");
    let outside = breakpoint_error(&mut session, &session_id, &other, 2, None).await?;
    assert!(outside.contains("path_outside_scope"), "{outside}");

    // Another tool replaces the hook: breakpoint set must report conflict and
    // leave the replacement hook in place.
    exec_lua(
        &mut session,
        &conn,
        "_G.b04_ext = function() end; debug.sethook(_G.b04_ext, 'l', 0); return true",
    )
    .await?;
    let conflict = breakpoint_error(&mut session, &session_id, &fixture, exec_line, None).await?;
    assert!(conflict.contains("hook_conflict"), "{conflict}");
    let external = exec_lua(
        &mut session,
        &conn,
        "local fn = debug.gethook(); return { same = rawequal(fn, _G.b04_ext) }",
    )
    .await?;
    assert_eq!(external["same"], json!(true), "{external}");
    exec_lua(&mut session, &conn, "debug.sethook(); return true").await?;
    stop_and_clear(&mut session, &session_id).await?;

    // File changes after capture start and after breakpoint set are detected.
    let session2 = start_variables(&mut session, &conn, &[&fixture], &["value", "x"]).await?;
    let set = set_breakpoint(&mut session, &session2, &fixture, exec_line, None, None).await?;
    let bp_id = set["data"]["breakpoint_id"].as_str().unwrap().to_string();
    let _ = bp_id;
    let modified = format!("{source}\n-- modified after capture start\n");
    fs::write(&fixture, &modified)?;
    let listed = list_breakpoints(&mut session, &session2).await?;
    let bp = &listed["data"]["breakpoints"][0];
    assert_eq!(bp["state"], json!("source_changed"), "{listed}");
    assert_eq!(bp["source_changed"], json!(true), "{listed}");
    assert!(
        listed["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning
                .as_str()
                .unwrap_or_default()
                .contains("source_changed")),
        "{listed}"
    );
    // The changed breakpoint was removed; triggering the already loaded
    // function must not produce a hit for it.
    exec_lua(&mut session, &conn, "return _G.B04.target(7)").await?;
    let events = read_all(&mut session, &session2).await?;
    assert!(
        !events
            .iter()
            .any(|event| event["type"] == json!("hit")
                && event["breakpoint_id"] == bp["breakpoint_id"]),
        "source-changed breakpoint still hit: {events:?}"
    );
    let changed_set = breakpoint_error(&mut session, &session2, &fixture, exec_line, None).await?;
    assert!(changed_set.contains("source_changed"), "{changed_set}");
    stop_and_clear(&mut session, &session2).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b05_unauthorized_refs_evicted_hits_and_revoked_reads_return_no_stale_data()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("b05.lua");
    let source = r#"local M = {}
local function inner(hidden_value, width)
    local marker = width + 1 -- b05-hit-line
    return marker
end
function M.outer(hidden_value, width)
    local result = inner(hidden_value, width)
    return result
end
return M
"#;
    fs::write(&fixture, source)?;
    let hit_line = line_of(source, "b05-hit-line");
    let inner_line = line_of(source, "local function inner");
    let outer_line = line_of(source, "function M.outer(");
    let target = start_target(dir.path(), "b05")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.B05 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;

    let session1 =
        start_variables(&mut session, &conn, &[&fixture], &["width", "password"]).await?;
    let unauthorized = breakpoint_error(
        &mut session,
        &session1,
        &fixture,
        hit_line,
        Some(vec!["hidden_value"]),
    )
    .await?;
    assert!(
        unauthorized.contains("unauthorized_variable"),
        "{unauthorized}"
    );
    let denied = breakpoint_error(
        &mut session,
        &session1,
        &fixture,
        hit_line,
        Some(vec!["password"]),
    )
    .await?;
    assert!(denied.contains("denied_variable"), "{denied}");
    set_breakpoint(
        &mut session,
        &session1,
        &fixture,
        hit_line,
        Some(vec!["width"]),
        None,
    )
    .await?;
    let secret = "TOP-SECRET-B05";
    exec_lua(
        &mut session,
        &conn,
        &format!("return _G.B05.outer('{secret}', 5)"),
    )
    .await?;
    let hit = wait_for_hit(&mut session, &session1, 0).await?;
    let hit_id = hit["hit_id"].as_str().unwrap().to_string();
    let frames = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session1, "hit_id": hit_id}),
    )
    .await?;
    let frame_list = frames["data"]["frames"].as_array().unwrap();
    let inner_frame = frame_list
        .iter()
        .find(|frame| frame["linedefined"] == json!(inner_line))
        .expect("inner frame");
    let outer_frame = frame_list
        .iter()
        .find(|frame| frame["linedefined"] == json!(outer_line))
        .expect("outer frame");
    let inner_frame_id = inner_frame["frame_id"].as_str().unwrap().to_string();
    let outer_frame_id = outer_frame["frame_id"].as_str().unwrap().to_string();
    let scopes = stack_call(
        &mut session,
        json!({
            "action": "scopes",
            "session_id": session1,
            "hit_id": hit_id,
            "frame_id": inner_frame_id
        }),
    )
    .await?;
    let locals_ref = scopes["data"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == json!("locals"))
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let variables = stack_call(
        &mut session,
        json!({
            "action": "variables",
            "session_id": session1,
            "hit_id": hit_id,
            "frame_id": inner_frame_id,
            "ref": locals_ref
        }),
    )
    .await?;
    let serialized = serde_json::to_string(&variables)?;
    assert!(
        !serialized.contains(secret),
        "unauthorized secret leaked: {serialized}"
    );
    assert!(
        !serialized.contains("hidden_value"),
        "unauthorized name leaked: {serialized}"
    );
    let items = variables["data"]["variables"].as_array().unwrap();
    let width = items
        .iter()
        .find_map(|item| value_field(item, "width"))
        .expect("authorized width missing");
    assert_eq!(width["value"], json!(5), "{width}");
    // Cross-frame reference is refused without returning any variable data.
    let cross = stack_call_raw(
        &mut session,
        json!({
            "action": "variables",
            "session_id": session1,
            "hit_id": hit_id,
            "frame_id": outer_frame_id,
            "ref": locals_ref
        }),
    )
    .await?;
    assert!(cross.contains("invalid_ref"), "{cross}");
    assert!(
        !cross.contains(secret),
        "cross-frame refusal leaked secret: {cross}"
    );
    stop_and_clear(&mut session, &session1).await?;

    // Eviction: create 17 hits; only the latest 16 snapshots stay readable.
    let session2 = start_variables(&mut session, &conn, &[&fixture], &["width"]).await?;
    for _ in 0..17 {
        set_breakpoint(
            &mut session,
            &session2,
            &fixture,
            hit_line,
            Some(vec!["width"]),
            Some(1),
        )
        .await?;
        exec_lua(
            &mut session,
            &conn,
            "return _G.B05.outer('EVICT-SECRET', 5)",
        )
        .await?;
    }
    let events = read_all(&mut session, &session2).await?;
    let hits: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == json!("hit"))
        .collect();
    assert_eq!(hits.len(), 17, "expected 17 hits: {events:?}");
    let first_hit_id = hits.first().unwrap()["hit_id"]
        .as_str()
        .unwrap()
        .to_string();
    let last_hit_id = hits.last().unwrap()["hit_id"].as_str().unwrap().to_string();
    let evicted = stack_call_raw(
        &mut session,
        json!({
            "action": "frames",
            "session_id": session2,
            "hit_id": first_hit_id
        }),
    )
    .await?;
    assert!(evicted.contains("hit_evicted"), "{evicted}");
    assert!(!evicted.contains("EVICT-SECRET"), "{evicted}");
    let latest = stack_call(
        &mut session,
        json!({
            "action": "frames",
            "session_id": session2,
            "hit_id": last_hit_id
        }),
    )
    .await?;
    assert_eq!(latest["data"]["hit_id"], json!(last_hit_id), "{latest}");
    let listed = list_breakpoints(&mut session, &session2).await?;
    assert_eq!(listed["data"]["hits_retained"], json!(16), "{listed}");
    assert!(
        listed["data"]["hits_evicted"].as_u64().unwrap_or(0) >= 1,
        "{listed}"
    );

    // Revocation clears cached hits; later stack and timeline reads fail
    // without returning the frozen value or secret.
    exec_lua(
        &mut session,
        &conn,
        "vim.cmd('NvimMcpDebugRevoke'); return vim.g.nvim_mcp_debug_status_text",
    )
    .await?;
    let revoked_stack = stack_call_raw(
        &mut session,
        json!({
            "action": "frames",
            "session_id": session2,
            "hit_id": last_hit_id
        }),
    )
    .await?;
    assert!(
        revoked_stack.contains("authorization_revoked")
            || revoked_stack.contains("authorization_invalidated"),
        "{revoked_stack}"
    );
    assert!(!revoked_stack.contains("EVICT-SECRET"), "{revoked_stack}");
    let revoked_read = session
        .call_raw(
            "debug_session",
            json!({"action": "read", "session_id": session2}),
        )
        .await
        .unwrap_err();
    assert!(
        revoked_read.contains("authorization_revoked")
            || revoked_read.contains("authorization_invalidated"),
        "{revoked_read}"
    );
    assert!(!revoked_read.contains("EVICT-SECRET"), "{revoked_read}");
    tokio::time::sleep(Duration::from_millis(250)).await;
    let closed = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session2}),
        )
        .await?;
    assert_eq!(closed["data"]["state"], json!("closed"), "{closed}");
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b06_budget_limits_high_frequency_and_exceptions_keep_target_editable()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("b06.lua");
    let mut source = String::from(
        r#"local M = {}
function M.deep(n, payload)
    local long = string.rep("z", 5000)
    if n <= 0 then
"#,
    );
    let mut names: Vec<String> = ["n", "payload", "long", "result", "marker"]
        .iter()
        .map(|name| name.to_string())
        .collect();
    for index in 1..=56 {
        source.push_str(&format!("        local v{index} = {index}\n"));
        names.push(format!("v{index}"));
    }
    source.push_str(
        r#"        local marker = payload -- b06-deep-line
        return marker
    end
    local result = M.deep(n - 1, payload)
    return result
end
function M.hot(n)
    local total = 0
    for i = 1, n do
        total = total + i -- b06-hot-line
    end
    return total
end
return M
"#,
    );
    fs::write(&fixture, &source)?;
    let deep_line = line_of(&source, "b06-deep-line");
    let hot_line = line_of(&source, "b06-hot-line");
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();

    let target = start_target(dir.path(), "b06")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(
        &mut session,
        &conn,
        &format!(
            "local M = dofile({}); _G.B06 = M; return true",
            lua_string(&fixture)
        ),
    )
    .await?;
    let session_id = start_variables(&mut session, &conn, &[&fixture], &name_refs).await?;
    // Deep call with a broad payload triggers frame and value/entry budgets.
    set_breakpoint(
        &mut session,
        &session_id,
        &fixture,
        deep_line,
        None,
        Some(1),
    )
    .await?;
    let deep_result = exec_lua(
        &mut session,
        &conn,
        r#"
        local payload = {}
        for i = 1, 300 do payload['k' .. i] = i end
        payload.long = string.rep('q', 5000)
        local marker = _G.B06.deep(20, payload)
        return { is_table = type(marker) == 'table', deep = marker.long and #marker.long }
        "#,
    )
    .await?;
    assert_eq!(deep_result["is_table"], json!(true), "{deep_result}");
    assert_eq!(deep_result["deep"], json!(5000), "{deep_result}");
    let hit = wait_for_hit(&mut session, &session_id, 0).await?;
    let hit_id = hit["hit_id"].as_str().unwrap().to_string();
    assert_eq!(
        hit["truncated"],
        json!(true),
        "deep hit budget not recorded: {hit}"
    );
    let reasons = hit["reasons"].as_array().unwrap();
    assert!(
        reasons.iter().any(|reason| reason == "frame_limit"),
        "frame budget not enforced: {hit}"
    );
    assert!(
        reasons
            .iter()
            .any(|reason| reason == "value_limit" || reason == "byte_limit"),
        "value/byte budget not enforced: {hit}"
    );
    let frames = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session_id, "hit_id": hit_id}),
    )
    .await?;
    let frame_list = frames["data"]["frames"].as_array().unwrap();
    assert_eq!(
        frame_list.len(),
        16,
        "frame count exceeded budget: {frames}"
    );
    assert_eq!(
        frames["data"]["limits"]["max_frames"],
        json!(16),
        "{frames}"
    );

    // High-frequency path: max_hits=3 counts exactly and auto-removes the
    // breakpoint while the loop keeps running without pausing.
    let hot_set =
        set_breakpoint(&mut session, &session_id, &fixture, hot_line, None, Some(3)).await?;
    let hot_bp = hot_set["data"]["breakpoint_id"]
        .as_str()
        .unwrap()
        .to_string();
    let started = Instant::now();
    let sum = exec_lua(&mut session, &conn, "return _G.B06.hot(10000)").await?;
    assert_eq!(sum, json!(50_005_000), "{sum}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "high-frequency breakpoint blocked the target"
    );
    let events = read_all(&mut session, &session_id).await?;
    let hot_hits: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == json!("hit") && event["breakpoint_id"] == json!(hot_bp))
        .collect();
    assert_eq!(hot_hits.len(), 3, "{events:?}");
    let listed = list_breakpoints(&mut session, &session_id).await?;
    let hot_entry = listed["data"]["breakpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|bp| bp["breakpoint_id"] == json!(hot_bp))
        .expect("hot breakpoint missing");
    assert_eq!(hot_entry["hit_count"], json!(3), "{listed}");
    assert_eq!(hot_entry["state"], json!("completed"), "{listed}");

    // An exception during capture and an independent edit both leave the
    // editor usable; the hook remains owned by this capture.
    exec_lua(
        &mut session,
        &conn,
        "local ok = pcall(function() error('b06-boom') end); return { ok = ok }",
    )
    .await?;
    let edited = exec_lua(
        &mut session,
        &conn,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, {'B06-EDIT'}); return vim.api.nvim_buf_get_lines(0, 0, -1, false)[1]",
    )
    .await?;
    assert_eq!(
        edited,
        json!("B06-EDIT"),
        "target not editable after capture exception"
    );
    let status = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?;
    assert_eq!(
        status["data"]["captured"]["coverage"]["variables"]["hook_state"],
        json!("owned"),
        "{status}"
    );
    stop_and_clear(&mut session, &session_id).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b07_canonical_breakpoint_authorization_and_reload_without_list()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let allowed = dir.path().join("allowed");
    let allowed_prefix = dir.path().join("allowed2");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&allowed)?;
    fs::create_dir_all(&allowed_prefix)?;
    fs::create_dir_all(&outside)?;
    let fixture = allowed.join("f.lua");
    let source = "local M = {}\nfunction M.run()\n    local config = { width = 7 }\n    local marker = config.width -- b07-hit\n    return marker\nend\nreturn M\n";
    fs::write(&fixture, source)?;
    let hit_line = line_of(source, "b07-hit");
    let outside_file = outside.join("outside.lua");
    fs::write(
        &outside_file,
        "local M = {}\nfunction M.run()\n    local config = { width = 9 }\n    return config.width -- escape\nend\nreturn M\n",
    )?;
    let escape_line = line_of(&fs::read_to_string(&outside_file)?, "-- escape");
    let escaped_link = allowed.join("link.lua");
    symlink(&outside_file, &escaped_link)?;
    let outside_dir_file = outside.join("g.lua");
    fs::write(&outside_dir_file, source)?;
    let escaped_dir = allowed.join("dirlink");
    symlink(&outside, &escaped_dir)?;
    let prefix_file = allowed_prefix.join("h.lua");
    fs::write(&prefix_file, source)?;
    let legal_link = allowed.join("legal.lua");
    symlink(&fixture, &legal_link)?;
    let missing = allowed.join("missing.lua");

    let target = start_target(dir.path(), "b07")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    let started = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": conn,
                "capture": ["variables"],
                "duration_ms": 60000,
                "filters": {"variables": {"roots": [allowed.display().to_string()], "names": ["config", "width"]}}
            }),
        )
        .await?;
    let session_id = started["data"]["session_id"].as_str().unwrap().to_string();

    for (path, line) in [
        (&escaped_link, escape_line),
        (&escaped_dir.join("g.lua"), hit_line),
        (&prefix_file, hit_line),
        (&missing, 1),
    ] {
        let error = breakpoint_error(&mut session, &session_id, path, line, None).await?;
        assert!(
            error.contains("path_outside_scope") || error.contains("source_missing"),
            "unauthorized path accepted {}: {error}",
            path.display()
        );
    }

    let legal =
        set_breakpoint(&mut session, &session_id, &legal_link, hit_line, None, None).await?;
    assert_eq!(legal["data"]["state"], json!("pending"), "{legal}");
    let path_text = lua_string(&legal_link);
    let ran = exec_lua(
        &mut session,
        &conn,
        &format!("local M = dofile({path_text}); return M.run()"),
    )
    .await?;
    assert_eq!(ran, json!(7), "{ran}");
    let hit = wait_for_hit(&mut session, &session_id, 0).await?;
    assert_eq!(hit["source_changed"].as_bool(), None, "{hit}");
    let hit_id = hit["hit_id"].as_str().unwrap().to_string();
    let frames = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session_id, "hit_id": hit_id}),
    )
    .await?;
    let frame_file = frames["data"]["frames"][0]["file"].as_str().unwrap_or("");
    assert!(
        frame_file == legal_link.to_string_lossy().as_ref()
            || frame_file == fs::canonicalize(&legal_link)?.to_string_lossy().as_ref(),
        "unexpected frame file {frame_file}: {frames}"
    );
    stop_and_clear(&mut session, &session_id).await?;

    // Bind two breakpoints, modify and reload one file without listing first.
    let changed_file = allowed.join("changed.lua");
    let changed_source = "local M = {}\nfunction M.run()\n    local config = { width = 7 }\n    local marker = config.width -- b07-changed\n    return marker\nend\nreturn M\n";
    fs::write(&changed_file, changed_source)?;
    let changed_line = line_of(changed_source, "b07-changed");
    let stable_file = allowed.join("stable.lua");
    fs::write(&stable_file, changed_source)?;
    let started2 = session
        .call(
            "debug_session",
            json!({
                "action": "start",
                "connection_id": conn,
                "capture": ["variables"],
                "duration_ms": 60000,
                "filters": {"variables": {"roots": [allowed.display().to_string()], "names": ["config", "width"]}}
            }),
        )
        .await?;
    let session2 = started2["data"]["session_id"].as_str().unwrap().to_string();
    let changed_set = set_breakpoint(
        &mut session,
        &session2,
        &changed_file,
        changed_line,
        None,
        None,
    )
    .await?;
    let stable_set = set_breakpoint(
        &mut session,
        &session2,
        &stable_file,
        changed_line,
        None,
        None,
    )
    .await?;
    let stable_bp = stable_set["data"]["breakpoint_id"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(
        &changed_file,
        changed_source.replace("width = 7", "width = 8"),
    )?;
    let changed_path = lua_string(&changed_file);
    let reloaded = exec_lua(
        &mut session,
        &conn,
        &format!("local M = dofile({changed_path}); return M.run()"),
    )
    .await?;
    assert_eq!(reloaded, json!(8), "{reloaded}");
    let changed_hit = wait_for_hit(&mut session, &session2, 0).await?;
    assert_eq!(
        changed_hit["breakpoint_id"], changed_set["data"]["breakpoint_id"],
        "{changed_hit}"
    );
    assert_eq!(changed_hit["source_changed"], json!(true), "{changed_hit}");
    assert_eq!(changed_hit["valid"], json!(false), "{changed_hit}");
    let changed_hit_id = changed_hit["hit_id"].as_str().unwrap().to_string();
    let refused = stack_call_raw(
        &mut session,
        json!({"action": "frames", "session_id": session2, "hit_id": changed_hit_id}),
    )
    .await?;
    assert!(refused.contains("source_changed"), "{refused}");

    let stable_path = lua_string(&stable_file);
    let stable_ran = exec_lua(
        &mut session,
        &conn,
        &format!("local M = dofile({stable_path}); return M.run()"),
    )
    .await?;
    assert_eq!(stable_ran, json!(7), "{stable_ran}");
    let after = changed_hit["receive_seq"].as_u64().unwrap_or(0);
    let stable_hit = wait_for_hit(&mut session, &session2, after).await?;
    assert_eq!(
        stable_hit["breakpoint_id"],
        json!(stable_bp),
        "{stable_hit}"
    );
    assert_eq!(stable_hit["source_changed"].as_bool(), None, "{stable_hit}");
    let stable_hit_id = stable_hit["hit_id"].as_str().unwrap().to_string();
    let stable_frames = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session2, "hit_id": stable_hit_id}),
    )
    .await?;
    assert!(
        stable_frames["data"]["frame_count"].as_u64().unwrap_or(0) >= 1,
        "{stable_frames}"
    );
    assert_eq!(
        stable_frames["data"]["hit_id"],
        json!(stable_hit_id),
        "{stable_frames}"
    );

    stop_and_clear(&mut session, &session2).await?;
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn b08_nested_values_and_unauthorized_frames_are_filtered_everywhere()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("b08.lua");
    let source = r#"local M = {}
local up = { width = 9, apiKey = "UP_CANARY", nested = { private_key = "DEEP_CANARY" } }
function M.run()
    local config = setmetatable(
        { token = "NESTED_CANARY", apiKey = "API_CANARY", private_key = "PRIV_CANARY", width = 7, nested = { secret = "NESTED_SECRET", ok = 5 } },
        { __index = function() _G.B08_META = (_G.B08_META or 0) + 1; return 0 end }
    )
    local marker = config.width -- b08-hit
    config.width = 99
    _G.B08_CONFIG = config
    _G.B08_UP = up
    return marker + up.width
end
return M
"#;
    fs::write(&fixture, source)?;
    let hit_line = line_of(source, "b08-hit");
    let caller = dir.path().join("caller.lua");
    fs::write(
        &caller,
        format!(
            "local config = 'CALLER_CANARY'\nlocal M = dofile({})\nlocal result = M.run()\nreturn result\n",
            lua_string(&fixture)
        ),
    )?;
    let target = start_target(dir.path(), "b08")?;
    let mut session = McpSession::start().await?;
    let conn = connect(&mut session, &target).await?;
    set_allow(&mut session, &conn).await?;
    exec_lua(&mut session, &conn, "vim.g.B08_META = 0; return true").await?;
    let session_id = start_variables(&mut session, &conn, &[&fixture], &["config", "up"]).await?;
    let set = set_breakpoint(&mut session, &session_id, &fixture, hit_line, None, None).await?;
    assert_eq!(set["data"]["state"], json!("pending"), "{set}");
    let caller_path = lua_string(&caller);
    let result = exec_lua(
        &mut session,
        &conn,
        &format!("return dofile({caller_path})"),
    )
    .await?;
    assert_eq!(result, json!(16), "{result}");
    let hit = wait_for_hit(&mut session, &session_id, 0).await?;
    let hit_id = hit["hit_id"].as_str().unwrap().to_string();

    // Target hit copy must already be filtered before Rust sees it.
    let handle_id = session
        .call(
            "debug_session",
            json!({"action": "status", "session_id": session_id}),
        )
        .await?["data"]["handle_id"]
        .as_str()
        .unwrap()
        .to_string();
    let raw_dump = exec_lua(
        &mut session,
        &conn,
        &format!("return require('nvim-mcp.runtime').hit_dump('{handle_id}')"),
    )
    .await?;
    let raw_text = serde_json::to_string(&raw_dump)?;
    for canary in [
        "NESTED_CANARY",
        "API_CANARY",
        "PRIV_CANARY",
        "NESTED_SECRET",
        "UP_CANARY",
        "DEEP_CANARY",
        "CALLER_CANARY",
    ] {
        assert!(
            !raw_text.contains(canary),
            "target hit copy leaked {canary}: {raw_text}"
        );
    }

    let frames = stack_call(
        &mut session,
        json!({"action": "frames", "session_id": session_id, "hit_id": hit_id}),
    )
    .await?;
    let frame_list = frames["data"]["frames"].as_array().unwrap();
    let authorized_frame = frame_list
        .iter()
        .find(|frame| frame["file"].as_str() == Some(fixture.to_string_lossy().as_ref()))
        .expect("authorized frame missing");
    let caller_frame = frame_list
        .iter()
        .find(|frame| frame["file"].as_str() == Some(caller.to_string_lossy().as_ref()))
        .unwrap_or_else(|| panic!("caller frame missing: {frames}"));
    assert_eq!(
        caller_frame["restricted_reason"],
        json!("frame_outside_authorized_scope"),
        "{caller_frame}"
    );
    let authorized_frame_id = authorized_frame["frame_id"].as_str().unwrap().to_string();
    let caller_frame_id = caller_frame["frame_id"].as_str().unwrap().to_string();
    let scopes = stack_call(
        &mut session,
        json!({"action": "scopes", "session_id": session_id, "hit_id": hit_id, "frame_id": authorized_frame_id}),
    )
    .await?;
    let locals_ref = scopes["data"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == json!("locals"))
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let upvalues_ref = scopes["data"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == json!("upvalues"))
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_string();
    let locals = stack_call(
        &mut session,
        json!({"action": "variables", "session_id": session_id, "hit_id": hit_id, "frame_id": authorized_frame_id, "ref": locals_ref}),
    )
    .await?;
    let upvalues = stack_call(
        &mut session,
        json!({"action": "variables", "session_id": session_id, "hit_id": hit_id, "frame_id": authorized_frame_id, "ref": upvalues_ref}),
    )
    .await?;
    let caller_scopes = stack_call(
        &mut session,
        json!({"action": "scopes", "session_id": session_id, "hit_id": hit_id, "frame_id": caller_frame_id}),
    )
    .await?;
    assert!(
        caller_scopes["data"]["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|scope| scope["count"] == json!(0)),
        "caller scopes were not restricted: {caller_scopes}"
    );
    let locals_config = locals["data"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == json!("config"))
        .expect("authorized config missing");
    assert_eq!(
        table_entry(&locals_config["value"], "width").unwrap()["value"],
        json!(7),
        "{locals_config}"
    );
    assert_eq!(table_entry(&locals_config["value"], "token"), None);
    assert_eq!(table_entry(&locals_config["value"], "apiKey"), None);
    assert_eq!(table_entry(&locals_config["value"], "private_key"), None);
    let nested = table_entry(&locals_config["value"], "nested").unwrap();
    assert_eq!(table_entry(nested, "secret"), None);
    assert_eq!(table_entry(nested, "ok").unwrap()["value"], json!(5));
    let up_item = upvalues["data"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == json!("up"))
        .expect("authorized upvalue missing");
    assert_eq!(
        table_entry(&up_item["value"], "width").unwrap()["value"],
        json!(9)
    );
    assert_eq!(table_entry(&up_item["value"], "apiKey"), None);
    let all_text = serde_json::to_string(&(frames, scopes, locals, upvalues))?;
    for canary in [
        "NESTED_CANARY",
        "API_CANARY",
        "PRIV_CANARY",
        "NESTED_SECRET",
        "UP_CANARY",
        "DEEP_CANARY",
        "CALLER_CANARY",
    ] {
        assert!(!all_text.contains(canary), "MCP response leaked {canary}");
    }
    // Hit-time snapshot is unchanged after mutating the original table and no
    // metamethod ran during capture or reads.
    let meta = exec_lua(
        &mut session,
        &conn,
        "return { hits = vim.g.B08_META, width = _G.B08_CONFIG.width, up_width = _G.B08_UP.width }",
    )
    .await?;
    assert_eq!(meta["hits"], json!(0), "metamethod invoked: {meta}");
    assert_eq!(meta["width"], json!(99), "{meta}");
    assert_eq!(meta["up_width"], json!(9), "{meta}");
    stop_and_clear(&mut session, &session_id).await?;
    session.close().await;
    Ok(())
}
