#![allow(clippy::await_holding_lock)]

use rmcp::serde_json::{Value, json};
use tracing_test::traced_test;

use super::test_support::*;
use crate::test_utils::*;

struct Live {
    service: Mcp,
    id: String,
    ipc: String,
    _nvim: NeovimIpcGuard,
    _lock: std::sync::MutexGuard<'static, ()>,
}

async fn start_nvim(ipc: &str, cfg: &str) -> NeovimIpcGuard {
    if cfg == "NONE" {
        setup_test_neovim_instance(ipc).await.expect("start nvim")
    } else {
        let child = setup_neovim_instance_ipc_advance(ipc, cfg, "").await;
        NeovimIpcGuard::new(child, ipc.to_string())
    }
}

/// Start Neovim with `cfg`, start the server and connect to the instance.
async fn live(cfg: &str) -> Live {
    let lock = test_lock();
    let ipc = generate_random_ipc_path();
    let nvim = start_nvim(&ipc, cfg).await;
    let service = mcp_service().await;
    let id = connect(&service, &ipc).await;
    Live {
        service,
        id,
        ipc,
        _nvim: nvim,
        _lock: lock,
    }
}

async fn connect(service: &Mcp, ipc: &str) -> String {
    let answer = call(service, "connect", json!({ "target": ipc }))
        .await
        .expect("connect");
    answer["connection_id"]
        .as_str()
        .expect("connection_id")
        .to_string()
}

/// Run Lua in a live instance and return the JSON value.
async fn lua(live: &Live, code: &str) -> Value {
    let answer = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": code, "format": "json" }),
    )
    .await
    .expect("exec_lua");
    answer["result"].clone()
}

fn array(value: &Value) -> &Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected array, got {value}"))
}

fn find(items: &[Value], predicate: impl Fn(&Value) -> bool) -> &Value {
    items
        .iter()
        .find(|item| predicate(item))
        .unwrap_or_else(|| panic!("no matching record in {items:?}"))
}

// =============================================================================
// U1/U3/U4: exec_lua format compatibility and default auto
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_exec_lua_default_auto_preserves_explicit_formats() -> TestResult {
    let live = live("NONE").await;

    // Omitted format and explicit auto both return native JSON.
    let omitted = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "return { a = 1 }" }),
    )
    .await?;
    assert_eq!(omitted["result"], json!({ "a": 1 }), "{omitted}");
    assert!(omitted.get("result_format").is_none(), "{omitted}");
    assert!(omitted.get("fallback_reason").is_none(), "{omitted}");
    let automatic = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "return { a = 1 }", "format": "auto" }),
    )
    .await?;
    assert_eq!(automatic, omitted);

    // Explicit debug keeps the legacy Debug rendering.
    let debug = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "return { a = 1 }", "format": "debug" }),
    )
    .await?;
    let rendered = debug["result"].as_str().unwrap();
    assert!(rendered.starts_with("Map("), "{rendered}");
    assert!(debug.get("result_format").is_none(), "{debug}");

    let strict = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "return { a = 1 }", "format": "json" }),
    )
    .await?;
    assert_eq!(strict["result"], json!({ "a": 1 }));

    // Auto falls back to Debug text with a finite reason; strict JSON errors.
    let fallback_code =
        "vim.g.lua_format_fallback = (vim.g.lua_format_fallback or 0) + 1; return string.char(255)";
    let fallback = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": fallback_code }),
    )
    .await?;
    assert!(
        fallback["result"]
            .as_str()
            .is_some_and(|text| text.contains("Utf8String")),
        "{fallback}"
    );
    assert_eq!(fallback["result_format"], json!("debug"), "{fallback}");
    assert_eq!(
        fallback["fallback_reason"],
        json!("invalid_utf8"),
        "{fallback}"
    );
    assert!(
        !fallback.to_string().contains("lua_format_fallback ="),
        "{fallback}"
    );
    let bad = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "return string.char(255)", "format": "json" }),
    )
    .await;
    match bad {
        Err(e) => assert_eq!(
            e.data.as_ref().and_then(|data| data.get("error_type")),
            Some(&json!("conversion_error")),
            "expected a conversion error: {e}"
        ),
        Ok(value) => panic!("expected a conversion error, got {value}"),
    }
    let count = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "return vim.g.lua_format_fallback", "format": "json" }),
    )
    .await?;
    assert_eq!(
        count["result"],
        json!(1),
        "fallback/conversion must not resend Lua"
    );

    // An explicit timeout is reported as such and is not retried.
    let slow = call(
        &live.service,
        "exec_lua",
        json!({
            "connection_id": live.id,
            "code": "vim.wait(500, function() return false end) return 1",
            "timeout_ms": 100
        }),
    )
    .await;
    assert!(slow.unwrap_err().contains("imeout"), "expected a timeout");

    // Unknown formats are rejected before Lua executes and list all options.
    let unknown = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "vim.g.lua_format_bad = true", "format": "xml" }),
    )
    .await
    .expect_err("unknown format");
    assert!(unknown.contains("auto"), "{unknown}");
    assert!(unknown.contains("debug"), "{unknown}");
    assert!(unknown.contains("json"), "{unknown}");
    let marker = call(
        &live.service,
        "exec_lua",
        json!({ "connection_id": live.id, "code": "return vim.g.lua_format_bad == nil", "format": "json" }),
    )
    .await?;
    assert_eq!(marker["result"], json!(true));
    Ok(())
}

// =============================================================================
// U2: instance identity and messages
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_get_environment_identifies_two_instances() -> TestResult {
    let _lock = test_lock();
    let service = mcp_service().await;

    let ipc_a = generate_random_ipc_path();
    let ipc_b = generate_random_ipc_path();
    let _nvim_a = start_nvim(&ipc_a, "NONE").await;
    let _nvim_b = start_nvim(&ipc_b, "NONE").await;
    let id_a = connect(&service, &ipc_a).await;
    let id_b = connect(&service, &ipc_b).await;

    let env_a = call(
        &service,
        "debug_get_environment",
        json!({ "connection_id": id_a }),
    )
    .await?;
    let env_b = call(
        &service,
        "debug_get_environment",
        json!({ "connection_id": id_b }),
    )
    .await?;

    for (env, id, ipc) in [(&env_a, &id_a, &ipc_a), (&env_b, &id_b, &ipc_b)] {
        assert_eq!(env["target"]["connection_id"], json!(id));
        assert_eq!(env["target"]["target"], json!(ipc));
        assert!(env["collected_at"].as_str().unwrap().ends_with('Z'));
        assert!(env["warnings"].as_array().unwrap().is_empty());
        assert!(
            env["data"]["version"]["string"]
                .as_str()
                .unwrap()
                .contains('.')
        );
        assert!(
            env["data"]["config"]["root"]
                .as_str()
                .unwrap()
                .ends_with("nvim")
        );
        assert_eq!(env["data"]["capabilities"]["lsp"], json!(true));
        assert_eq!(env["data"]["source"], json!("observed"));
        let config = env["data"]["config"].as_object().unwrap();
        assert!(
            !config.contains_key("argv"),
            "raw argv must not be reported"
        );
        assert_eq!(config["launch"]["clean"], json!(false));
        assert_eq!(config["launch"]["listen"], json!(true));
        assert!(config["launch"]["startup_commands"].is_number());
    }
    assert_ne!(env_a["data"]["pid"], env_b["data"]["pid"]);

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_get_messages_pages_and_keeps_unicode() -> TestResult {
    let live = live("NONE").await;

    let empty = call(
        &live.service,
        "debug_get_messages",
        json!({ "connection_id": live.id, "limit": 1 }),
    )
    .await?;
    assert!(array(&empty["data"]["lines"]).is_empty());
    assert_eq!(empty["page"]["returned"], json!(0));
    assert_eq!(empty["page"]["next_cursor"], Value::Null);

    lua(
        &live,
        "vim.api.nvim_echo({{ '第一行\\n第二行 ' .. string.rep('中', 300) }}, true, {})",
    )
    .await;

    let first = call(
        &live.service,
        "debug_get_messages",
        json!({ "connection_id": live.id, "limit": 1 }),
    )
    .await?;
    let lines = array(&first["data"]["lines"]);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].as_str().unwrap().contains("第二行 中中中"));
    assert_eq!(first["page"]["next_cursor"], json!(1));
    assert!(first["page"]["total"].as_u64().unwrap() >= 2);

    let second = call(
        &live.service,
        "debug_get_messages",
        json!({ "connection_id": live.id, "limit": 1, "cursor": 1 }),
    )
    .await?;
    let lines = array(&second["data"]["lines"]);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].as_str().unwrap().contains("第一行"));
    assert_eq!(second["data"]["source"], json!("observed"));
    Ok(())
}

// =============================================================================
// U3: origins
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_keymap_reports_buffer_local_override() -> TestResult {
    // AE1: setup lives in fixtures, so every MCP request is structured.
    let _lock = test_lock();

    let local_ipc = generate_random_ipc_path();
    let _local_nvim = start_nvim(&local_ipc, &fixture("debug/ae1/local/init.lua")).await;
    let service = mcp_service().await;
    let local_id = connect(&service, &local_ipc).await;

    let position = call(
        &service,
        "cursor_position",
        json!({ "connection_id": local_id }),
    )
    .await?;
    let buffer = position["buffer_id"].as_u64().unwrap();
    let window = position["window_id"].clone();

    let keymap = call(
        &service,
        "debug_inspect_keymap",
        json!({ "connection_id": local_id, "mode": "n", "lhs": "gd", "buffer": buffer }),
    )
    .await?;
    let effective = &keymap["data"]["effective"];
    assert!(
        effective["scope"].as_str().unwrap().starts_with("buffer:"),
        "{effective}"
    );
    assert!(effective["scope"].as_str().unwrap().ends_with("main.go"));
    assert_eq!(effective["desc"], json!("buffer-local gd"));
    assert_eq!(effective["source"], json!("observed"));
    assert!(effective["basis"].as_str().unwrap().contains("maparg"));

    // Both definitions stay visible: the global one is not lost.
    let definitions = array(&keymap["data"]["definitions"]);
    assert_eq!(definitions.len(), 2);
    let global = find(definitions, |d| d["scope"] == json!("global"));
    assert_eq!(global["desc"], json!("global gd"));
    let local = find(definitions, |d| d["scope"] != json!("global"));
    assert_eq!(local["desc"], json!("buffer-local gd"));

    // The second fact: no language server client is attached.
    let lsp = call(
        &service,
        "debug_inspect_lsp",
        json!({ "connection_id": local_id, "buffer": buffer }),
    )
    .await?;
    assert_eq!(lsp["data"]["definition"]["available"], json!(false));
    assert!(
        lsp["data"]["definition"]["basis"]
            .as_str()
            .unwrap()
            .contains("no language server client is attached")
    );

    // The query never switched the current window.
    let after = call(
        &service,
        "cursor_position",
        json!({ "connection_id": local_id }),
    )
    .await?;
    assert_eq!(after["window_id"], window);

    // A second fixture has only the global mapping: the restored state.
    let global_ipc = generate_random_ipc_path();
    let _global_nvim = start_nvim(&global_ipc, &fixture("debug/ae1/global/init.lua")).await;
    let global_id = connect(&service, &global_ipc).await;
    let global_pos = call(
        &service,
        "cursor_position",
        json!({ "connection_id": global_id }),
    )
    .await?;
    let global_buffer = global_pos["buffer_id"].as_u64().unwrap();
    let restored = call(
        &service,
        "debug_inspect_keymap",
        json!({ "connection_id": global_id, "mode": "n", "lhs": "gd", "buffer": global_buffer }),
    )
    .await?;
    assert_eq!(restored["data"]["effective"]["scope"], json!("global"));
    assert_eq!(array(&restored["data"]["definitions"]).len(), 1);
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_option_per_window_and_conflicting_target() -> TestResult {
    let live = live(&fixture("debug/config/init.lua")).await;

    let windows = lua(
        &live,
        "vim.cmd('split') \
         local w2 = vim.api.nvim_get_current_win() \
         vim.wo[w2].number = true \
         vim.cmd('wincmd p') \
         local w1 = vim.api.nvim_get_current_win() \
         vim.wo[w1].number = false \
         return { w1 = w1, w2 = w2 }",
    )
    .await;
    let (w1, w2) = (windows["w1"].clone(), windows["w2"].clone());

    let first = call(
        &live.service,
        "debug_inspect_option",
        json!({ "connection_id": live.id, "name": "number", "window": w1 }),
    )
    .await?;
    assert_eq!(first["data"]["value"], json!(false));
    assert_eq!(first["data"]["scope"], json!("win"));

    let second = call(
        &live.service,
        "debug_inspect_option",
        json!({ "connection_id": live.id, "name": "number", "window": w2 }),
    )
    .await?;
    assert_eq!(second["data"]["value"], json!(true));

    // A window and a buffer that do not belong together are refused.
    // The other window gets its own buffer, so window and buffer disagree.
    let other = lua(
        &live,
        "vim.cmd('wincmd p') vim.cmd('enew') return vim.api.nvim_get_current_buf()",
    )
    .await;
    let conflict = call(
        &live.service,
        "debug_inspect_option",
        json!({ "connection_id": live.id, "name": "number", "window": w1, "buffer": other }),
    )
    .await;
    assert!(conflict.unwrap_err().contains("conflicting target"));

    // The buffer-local option reports where it was last set.
    let shiftwidth = call(
        &live.service,
        "debug_inspect_option",
        json!({ "connection_id": live.id, "name": "shiftwidth" }),
    )
    .await?;
    assert_eq!(shiftwidth["data"]["value"], json!(4));
    assert_eq!(shiftwidth["data"]["scope"], json!("buf"));
    assert!(
        shiftwidth["data"]["last_set"]["script"]
            .as_str()
            .unwrap()
            .ends_with("config/init.lua")
    );
    assert!(shiftwidth["data"]["last_set"]["line"].as_u64().is_some());
    assert_eq!(shiftwidth["data"]["last_set"]["known"], json!(true));

    // An option that was never set has no known origin.
    let untouched = call(
        &live.service,
        "debug_inspect_option",
        json!({ "connection_id": live.id, "name": "textwidth" }),
    )
    .await?;
    assert_eq!(untouched["data"]["last_set"]["known"], json!(false));
    assert_eq!(untouched["data"]["last_set"]["script"], Value::Null);

    let unknown = call(
        &live.service,
        "debug_inspect_option",
        json!({ "connection_id": live.id, "name": "definitely_not_an_option" }),
    )
    .await;
    assert!(unknown.unwrap_err().contains("Unknown option"));
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_autocmd_lists_both_callbacks_without_running_them() -> TestResult {
    let live = live(&fixture("debug/config/init.lua")).await;
    lua(
        &live,
        "vim.api.nvim_create_autocmd('BufWritePost', { group = 'DebugFixture', pattern = '*', callback = print })",
    )
    .await;

    let save = call(
        &live.service,
        "debug_inspect_autocmd",
        json!({ "connection_id": live.id, "event": "BufWritePre", "group": "DebugFixture" }),
    )
    .await?;
    let definitions = array(&save["data"]["definitions"]);
    assert_eq!(
        definitions.len(),
        2,
        "both callbacks of the group are listed"
    );
    for definition in definitions {
        assert_eq!(definition["group"], json!("DebugFixture"));
        assert_eq!(definition["pattern"], json!("*"));
        assert_eq!(definition["scope"], json!("global"));
        assert_eq!(definition["source"], json!("observed"));
        let info = &definition["definition"];
        assert!(
            info["source"]
                .as_str()
                .unwrap()
                .ends_with("config/init.lua")
        );
        assert!(info["line"].as_u64().unwrap() > 0);
        assert_eq!(info["known"], json!(true));
    }

    // A callback without a Lua definition keeps an unknown line.
    let post = call(
        &live.service,
        "debug_inspect_autocmd",
        json!({ "connection_id": live.id, "event": "BufWritePost", "group": "DebugFixture" }),
    )
    .await?;
    let definitions = array(&post["data"]["definitions"]);
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0]["definition"]["known"], json!(false));
    assert_eq!(definitions[0]["definition"]["line"], Value::Null);

    // Listing callbacks does not run them.
    let ran = lua(
        &live,
        "return { a = vim.g.write_pre_a or 0, b = vim.g.write_pre_b or 0 }",
    )
    .await;
    assert_eq!(ran, json!({ "a": 0, "b": 0 }));

    let unknown = call(
        &live.service,
        "debug_inspect_autocmd",
        json!({ "connection_id": live.id, "event": "NoSuchEvent" }),
    )
    .await;
    assert!(unknown.is_err());
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_command_shows_global_and_local_without_running() -> TestResult {
    let live = live(&fixture("debug/config/init.lua")).await;

    let both = call(
        &live.service,
        "debug_inspect_command",
        json!({ "connection_id": live.id, "name": "DebugBoth" }),
    )
    .await?;
    let definitions = array(&both["data"]["definitions"]);
    assert_eq!(definitions.len(), 2);
    let global = find(definitions, |d| d["scope"] == json!("global"));
    assert!(
        global["definition"]
            .as_str()
            .unwrap()
            .contains("debug_global_ran")
    );
    assert!(global.get("effective").is_none());
    let local = find(definitions, |d| d["scope"] != json!("global"));
    assert!(local["scope"].as_str().unwrap().starts_with("buffer:"));
    assert!(
        local["definition"]
            .as_str()
            .unwrap()
            .contains("debug_buffer_ran")
    );
    assert_eq!(local["effective"], json!(true));

    let ran = lua(
        &live,
        "return { global_ran = vim.g.debug_global_ran or 0, buffer_ran = vim.g.debug_buffer_ran or 0 }",
    )
    .await;
    assert_eq!(ran, json!({ "global_ran": 0, "buffer_ran": 0 }));

    let missing = call(
        &live.service,
        "debug_inspect_command",
        json!({ "connection_id": live.id, "name": "DebugMissing" }),
    )
    .await?;
    assert!(array(&missing["data"]["definitions"]).is_empty());
    assert!(!array(&missing["warnings"]).is_empty());
    Ok(())
}

// =============================================================================
// U4: runtime and plugins
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_runtime_reports_candidates_without_loading() -> TestResult {
    let live = live(&fixture("debug/plugins/init.lua")).await;

    let dup = call(
        &live.service,
        "debug_inspect_runtime",
        json!({ "connection_id": live.id, "module": "dupmod" }),
    )
    .await?;
    assert_eq!(array(&dup["data"]["candidates"]).len(), 2);
    assert_eq!(dup["data"]["loaded"], json!(false));

    // After the module is cached, several candidates cannot be told apart.
    lua(&live, "require('dupmod')").await;
    let cached = call(
        &live.service,
        "debug_inspect_runtime",
        json!({ "connection_id": live.id, "module": "dupmod" }),
    )
    .await?;
    assert_eq!(cached["data"]["loaded"], json!(true));
    assert_eq!(cached["data"]["loaded_source"]["source"], json!("unknown"));

    // A cached module without file evidence only yields candidates.
    let ghost = call(
        &live.service,
        "debug_inspect_runtime",
        json!({ "connection_id": live.id, "module": "ghost" }),
    )
    .await?;
    assert_eq!(ghost["data"]["loaded"], json!(true));
    assert!(array(&ghost["data"]["candidates"]).is_empty());
    assert_eq!(ghost["data"]["loaded_source"]["source"], json!("unknown"));
    assert!(!array(&ghost["warnings"]).is_empty());

    // The query itself never requires the module.
    let untouched = call(
        &live.service,
        "debug_inspect_runtime",
        json!({ "connection_id": live.id, "module": "never_loaded" }),
    )
    .await?;
    assert_eq!(untouched["data"]["loaded"], json!(false));
    let loaded = lua(&live, "return package.loaded['never_loaded'] ~= nil").await;
    assert_eq!(loaded, json!(false));

    let filtered = call(
        &live.service,
        "debug_inspect_runtime",
        json!({ "connection_id": live.id, "filter": "lazy.core" }),
    )
    .await?;
    let modules: Vec<&str> = array(&filtered["data"]["candidates"])
        .iter()
        .map(|c| c["module"].as_str().unwrap())
        .collect();
    assert!(modules.contains(&"lazy.core.config"));
    assert!(modules.contains(&"lazy.core.util"));
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_plugin_reports_lazy_sample_states() -> TestResult {
    let live = live(&fixture("debug/plugins/init.lua")).await;

    let all = call(
        &live.service,
        "debug_inspect_plugin",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert_eq!(all["data"]["manager"]["name"], json!("lazy.nvim"));
    assert_eq!(
        all["data"]["manager"]["version"]["value"],
        json!("sample-1")
    );
    assert_eq!(
        all["data"]["manager"]["version"]["source"],
        json!("observed")
    );
    assert_eq!(all["data"]["manager"]["errors"]["available"], json!(true));

    let plugins = array(&all["data"]["plugins"]);
    let by_name = |name: &str| find(plugins, |p| p["name"] == json!(name)).clone();

    let alpha = by_name("alpha");
    assert_eq!(alpha["status"], json!("not_loaded"));
    assert_eq!(alpha["triggers"]["event"], json!("VeryLazy"));
    assert_eq!(alpha["dependencies"], json!(["delta"]));
    assert_eq!(
        alpha["loaded_evidence"]["manager_loaded_flag"],
        json!(false)
    );

    let beta = by_name("beta");
    assert_eq!(beta["status"], json!("loaded"));
    assert_eq!(beta["triggers"]["cmd"], json!("Beta"));

    let gamma = by_name("gamma");
    assert_eq!(gamma["status"], json!("not_installed"));
    assert_eq!(gamma["errors"], json!(["sample: gamma is not installed"]));

    let delta = by_name("delta");
    assert_eq!(delta["status"], json!("not_loaded"));
    assert_eq!(delta["dependents"], json!(["alpha"]));
    assert!(
        delta["triggers"]["cond"]
            .as_str()
            .unwrap()
            .starts_with("function")
    );

    // Dependency cycles terminate.
    assert_eq!(by_name("loop1")["dependents"], json!(["loop2"]));
    assert_eq!(by_name("loop2")["dependents"], json!(["loop1"]));

    // The query did not load anything.
    let loaded = lua(&live, "return package.loaded['alpha'] ~= nil").await;
    assert_eq!(loaded, json!(false));

    let one = call(
        &live.service,
        "debug_inspect_plugin",
        json!({ "connection_id": live.id, "name": "alpha" }),
    )
    .await?;
    assert_eq!(array(&one["data"]["plugins"]).len(), 1);

    let unknown = call(
        &live.service,
        "debug_inspect_plugin",
        json!({ "connection_id": live.id, "name": "nope" }),
    )
    .await?;
    assert!(array(&unknown["data"]["plugins"]).is_empty());
    assert!(!array(&unknown["warnings"]).is_empty());
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_plugin_without_manager_reports_unknown_state() -> TestResult {
    let live = live("NONE").await;
    let answer = call(
        &live.service,
        "debug_inspect_plugin",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert_eq!(answer["data"]["manager"]["name"], json!("none"));
    for plugin in array(&answer["data"]["plugins"]) {
        assert_eq!(plugin["status"], json!("unknown"), "{plugin}");
    }
    assert!(!array(&answer["warnings"]).is_empty());
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_plugin_reads_real_lazy_nvim_tables() -> TestResult {
    let live = live(&fixture("debug/plugins/lazy-upstream/init.lua")).await;
    let answer = call(
        &live.service,
        "debug_inspect_plugin",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert_eq!(answer["data"]["manager"]["name"], json!("lazy.nvim"));
    assert_eq!(answer["data"]["manager"]["source"], json!("observed"));
    let plugins = array(&answer["data"]["plugins"]);
    let by_name = |name: &str| find(plugins, |p| p["name"] == json!(name)).clone();

    // Real lazy.nvim sets `_.loaded` to a table (start/time) once loaded.
    let loaded = by_name("dummy_loaded");
    assert_eq!(loaded["status"], json!("loaded"), "{loaded}");
    assert_eq!(
        loaded["loaded_evidence"]["manager_loaded_flag"],
        json!(true)
    );
    assert!(loaded["loaded_evidence"]["manager_loaded_value"].is_object());

    // A lazy plugin that has not loaded has no `_.loaded` field.
    let lazy = by_name("dummy_lazy");
    assert_eq!(lazy["status"], json!("not_loaded"), "{lazy}");
    assert_eq!(lazy["loaded_evidence"]["manager_loaded_flag"], json!(false));
    assert_eq!(lazy["loaded_evidence"]["manager_loaded_value"], Value::Null);
    assert_eq!(lazy["loaded_evidence"]["module_cache"], json!("missing"));

    // A same-named module cache is reported separately and does not claim
    // that lazy.nvim finished loading the plugin.
    let cached = by_name("dummy_cached");
    assert_eq!(cached["status"], json!("module_cached"), "{cached}");
    assert_eq!(cached["loaded_evidence"]["module_cache"], json!("loaded"));
    assert_eq!(cached["loaded_evidence"]["package_loaded"], json!(true));
    assert_eq!(
        cached["loaded_evidence"]["manager_loaded_flag"],
        json!(false)
    );
    Ok(())
}

// =============================================================================
// U6: trace
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_trace_records_observed_events_only() -> TestResult {
    let live = live(&fixture("debug/config/init.lua")).await;

    let file = tempfile::tempdir()?;
    let path = file.path().join("note.txt");
    std::fs::write(&path, "hello")?;
    lua(
        &live,
        &format!(
            "vim.cmd('edit {}')",
            path.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .await;

    let started = call(
        &live.service,
        "debug_trace",
        json!({
            "connection_id": live.id,
            "action": "start",
            "events": ["BufWritePre", "BufWritePost"],
            "duration_ms": 30000,
            "capacity": 10
        }),
    )
    .await?;
    let trace_id = started["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(started["data"]["trace"]["state"], json!("active"));

    lua(&live, "vim.cmd('silent write')").await;

    let page = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": trace_id }),
    )
    .await?;
    let events = array(&page["data"]["events"]);
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    // One save, one BufWritePre event, although two callbacks are registered.
    assert_eq!(kinds, vec!["BufWritePre", "BufWritePost"]);
    assert_eq!(events[0]["seq"], json!(1));
    assert!(events[0]["time_ms"].as_f64().unwrap() >= 0.0);
    assert_eq!(events[0]["source"], json!("observed"));
    assert_eq!(page["data"]["dropped"], json!(0));

    let registered = call(
        &live.service,
        "debug_inspect_autocmd",
        json!({ "connection_id": live.id, "event": "BufWritePre", "group": "DebugFixture" }),
    )
    .await?;
    assert_eq!(array(&registered["data"]["definitions"]).len(), 2);
    let counters = lua(
        &live,
        "return { a = vim.g.write_pre_a, b = vim.g.write_pre_b }",
    )
    .await;
    assert_eq!(counters, json!({ "a": 1, "b": 1 }));
    assert_eq!(counters, json!({ "a": 1, "b": 1 }));

    // After stop the record is frozen and the observer is gone.
    let stopped = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "stop", "trace_id": trace_id }),
    )
    .await?;
    assert_eq!(stopped["data"]["stopped"]["stopped"], json!(true));
    assert_eq!(stopped["data"]["trace"]["state"], json!("stopped"));

    lua(&live, "vim.cmd('silent write')").await;
    let frozen = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": trace_id }),
    )
    .await?;
    assert_eq!(array(&frozen["data"]["events"]).len(), 2);

    let group = lua(
        &live,
        &format!("return pcall(vim.api.nvim_get_autocmds, {{ group = 'nvim_mcp_debug_trace_{trace_id}' }})"),
    )
    .await;
    // A chunk returns its first value only: the `false` of pcall.
    assert_eq!(group, json!(false), "the observer group must be removed");

    let cleared = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "clear", "trace_id": trace_id }),
    )
    .await?;
    assert_eq!(cleared["data"]["cleared"], json!(true));
    let gone = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": trace_id }),
    )
    .await;
    assert!(gone.unwrap_err().contains("unknown trace"));
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_trace_capacity_parallel_traces_and_expiry() -> TestResult {
    let live = live(&fixture("debug/config/init.lua")).await;

    let start = |events: Value, capacity: usize, duration: u64| {
        let service = &live.service;
        let id = live.id.clone();
        async move {
            call(
                service,
                "debug_trace",
                json!({
                    "connection_id": id,
                    "action": "start",
                    "events": events,
                    "capacity": capacity,
                    "duration_ms": duration
                }),
            )
            .await
            .unwrap()
        }
    };
    let fire = || async {
        lua(
            &live,
            "vim.api.nvim_exec_autocmds('User', { pattern = 'DebugFixtureEvent' })",
        )
        .await
    };
    let get = |trace_id: String| {
        let service = &live.service;
        let id = live.id.clone();
        async move {
            call(
                service,
                "debug_trace",
                json!({ "connection_id": id, "action": "get", "trace_id": trace_id }),
            )
            .await
            .unwrap()
        }
    };

    let small = start(json!(["User"]), 2, 30000).await;
    let small_id = small["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let large = start(json!(["User"]), 10, 30000).await;
    let large_id = large["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();

    for _ in 0..3 {
        fire().await;
    }

    // Capacity two, three events: the oldest one is lost and the cursor shows it.
    let page = get(small_id.clone()).await;
    let seqs: Vec<u64> = array(&page["data"]["events"])
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![2, 3]);
    assert_eq!(page["data"]["dropped"], json!(1));
    assert_eq!(page["data"]["first_seq"], json!(2));
    assert_eq!(page["data"]["total_seen"], json!(3));

    let after = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": small_id, "after": 2 }),
    )
    .await?;
    assert_eq!(array(&after["data"]["events"]).len(), 1);
    assert_eq!(after["data"]["after_next"], json!(3));

    // Stopping one trace leaves the other and the user group alone.
    call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "stop", "trace_id": small_id }),
    )
    .await?;
    fire().await;
    let large_page = get(large_id.clone()).await;
    assert_eq!(array(&large_page["data"]["events"]).len(), 4);
    let user_group = call(
        &live.service,
        "debug_inspect_autocmd",
        json!({ "connection_id": live.id, "event": "User", "group": "DebugFixture" }),
    )
    .await?;
    assert_eq!(array(&user_group["data"]["definitions"]).len(), 1);

    // A trace that expires on its own leaves no listener and no data.
    let brief = start(json!(["User"]), 5, 1000).await;
    let brief_id = brief["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
    let expired = get(brief_id.clone()).await;
    assert_eq!(expired["data"]["known"], json!(false));
    assert_eq!(expired["data"]["retained"], json!(false));
    let group = lua(
        &live,
        &format!("return pcall(vim.api.nvim_get_autocmds, {{ group = 'nvim_mcp_debug_trace_{brief_id}' }})"),
    )
    .await;
    assert_eq!(group, json!(false));
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_trace_handle_is_invalid_after_reconnect() -> TestResult {
    let live = live("NONE").await;
    let started = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "start", "events": ["BufWritePre"] }),
    )
    .await?;
    let trace_id = started["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Reconnecting to the same address starts a new connection generation.
    let reconnected = call(&live.service, "connect", json!({ "target": live.ipc })).await?;
    assert_eq!(reconnected["connection_id"], json!(live.id));

    let stale = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": trace_id }),
    )
    .await;
    assert!(stale.unwrap_err().contains("earlier connection"));
    Ok(())
}

// =============================================================================
// U7: snapshots
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_snapshot_diff_reports_only_real_changes() -> TestResult {
    let _lock = test_lock();
    let service = mcp_service().await;
    let cfg = fixture("debug/config/init.lua");

    let ipc_a = generate_random_ipc_path();
    let ipc_b = generate_random_ipc_path();
    let _nvim_a = start_nvim(&ipc_a, &cfg).await;
    let _nvim_b = start_nvim(&ipc_b, &cfg).await;
    let id_a = connect(&service, &ipc_a).await;
    let id_b = connect(&service, &ipc_b).await;

    let sections = json!(["options", "keymaps", "commands", "autocmds"]);
    let snapshot = |id: String, sections: Value| {
        let service = &service;
        async move {
            call(
                service,
                "debug_snapshot",
                json!({ "action": "create", "connection_id": id, "sections": sections }),
            )
            .await
            .unwrap()
        }
    };

    let first = snapshot(id_a.clone(), sections.clone()).await;
    let first_id = first["data"]["snapshot"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let same = snapshot(id_b.clone(), sections.clone()).await;
    let same_id = same["data"]["snapshot"]["id"].as_str().unwrap().to_string();

    // The same configuration in another process differs only in internal IDs.
    let identical = call(
        &service,
        "debug_snapshot",
        json!({ "action": "diff", "snapshot_id": first_id, "other_snapshot_id": same_id }),
    )
    .await?;
    assert_eq!(identical["data"]["summary"]["added"], json!(0));
    assert_eq!(identical["data"]["summary"]["removed"], json!(0));
    assert_eq!(identical["data"]["summary"]["changed"], json!(0));
    for section in array(&identical["data"]["sections"]) {
        assert_eq!(section["status"], json!("compared"), "{section}");
    }

    // Real changes: one new mapping, one removed callback, one option.
    lua_on(
        &service,
        &id_a,
        "vim.keymap.set('n', 'gz', '<Cmd>echo 1<CR>', { desc = 'added' })",
    )
    .await;
    lua_on(
        &service,
        &id_a,
        "vim.api.nvim_del_autocmd(vim.api.nvim_get_autocmds({ event = 'User', group = 'DebugFixture' })[1].id)",
    )
    .await;
    lua_on(&service, &id_a, "vim.opt.shiftwidth = 2").await;
    let changed = snapshot(id_a.clone(), sections.clone()).await;
    let changed_id = changed["data"]["snapshot"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let diff = call(
        &service,
        "debug_snapshot",
        json!({ "action": "diff", "snapshot_id": first_id, "other_snapshot_id": changed_id }),
    )
    .await?;
    let section = |name: &str| {
        find(array(&diff["data"]["sections"]), |s| {
            s["section"] == json!(name)
        })
        .clone()
    };

    let keymaps = section("keymaps");
    assert_eq!(array(&keymaps["added"]).len(), 1);
    assert_eq!(keymaps["added"][0]["lhs"], json!("gz"));
    assert!(array(&keymaps["removed"]).is_empty());

    let autocmds = section("autocmds");
    assert_eq!(array(&autocmds["removed"]).len(), 1);
    assert_eq!(autocmds["removed"][0]["event"], json!("User"));
    assert!(array(&autocmds["added"]).is_empty());

    let options = section("options");
    assert_eq!(array(&options["changed"]).len(), 1);
    assert_eq!(options["changed"][0]["key"], json!("shiftwidth|global"));
    assert_eq!(options["changed"][0]["before"]["value"], json!(4));
    assert_eq!(options["changed"][0]["after"]["value"], json!(2));

    // Snapshots stay comparable after the source connection is gone.
    call(&service, "disconnect", json!({ "connection_id": id_a })).await?;
    let after_disconnect = call(
        &service,
        "debug_snapshot",
        json!({ "action": "diff", "snapshot_id": first_id, "other_snapshot_id": changed_id }),
    )
    .await?;
    assert_eq!(after_disconnect["data"]["summary"], diff["data"]["summary"]);

    let listed = call(&service, "debug_snapshot", json!({ "action": "list" })).await?;
    assert_eq!(array(&listed["data"]["snapshots"]).len(), 3);

    let deleted = call(
        &service,
        "debug_snapshot",
        json!({ "action": "delete", "snapshot_id": first_id }),
    )
    .await?;
    assert_eq!(deleted["data"]["deleted"], json!(true));
    let again = call(
        &service,
        "debug_snapshot",
        json!({ "action": "delete", "snapshot_id": first_id }),
    )
    .await?;
    assert_eq!(
        again["data"]["deleted"],
        json!(false),
        "snapshot delete is idempotent: a repeated delete reports false"
    );
    let remaining = call(&service, "debug_snapshot", json!({ "action": "list" })).await?;
    let remaining_ids: Vec<&str> = array(&remaining["data"]["snapshots"])
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .collect();
    assert_eq!(remaining_ids.len(), 2, "{remaining}");
    assert!(remaining_ids.contains(&same_id.as_str()), "{remaining}");
    assert!(remaining_ids.contains(&changed_id.as_str()), "{remaining}");
    assert!(!remaining_ids.contains(&first_id.as_str()), "{remaining}");

    let unknown = call(
        &service,
        "debug_snapshot",
        json!({ "action": "create", "connection_id": id_b, "sections": ["nope"] }),
    )
    .await;
    assert!(unknown.unwrap_err().contains("unknown section"));

    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_snapshot_does_not_pair_unnamed_buffers() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        "vim.keymap.set('n', 'gu', '<Cmd>echo 1<CR>', { buffer = 0 })",
    )
    .await;

    let create = || async {
        call(
            &live.service,
            "debug_snapshot",
            json!({ "action": "create", "connection_id": live.id, "sections": ["keymaps"] }),
        )
        .await
        .unwrap()
    };
    let a = create().await;
    let b = create().await;
    let diff = call(
        &live.service,
        "debug_snapshot",
        json!({
            "action": "diff",
            "snapshot_id": a["data"]["snapshot"]["id"],
            "other_snapshot_id": b["data"]["snapshot"]["id"]
        }),
    )
    .await?;
    let keymaps = find(array(&diff["data"]["sections"]), |s| {
        s["section"] == json!("keymaps")
    });
    assert!(array(&keymaps["added"]).is_empty());
    assert!(array(&keymaps["removed"]).is_empty());
    assert_eq!(array(&keymaps["uncomparable"]).len(), 2);
    Ok(())
}

// =============================================================================
// U10: language services
// =============================================================================

const FAKE_LSP: &str = r#"
local function server(dispatchers)
    local closing = false
    return {
        request = function(method, _, handler)
            if method == "initialize" then
                handler(nil, { capabilities = { textDocumentSync = 1, documentFormattingProvider = true } })
            else
                handler(nil, nil)
            end
            return true, 1
        end,
        notify = function(method)
            if method == "exit" then
                dispatchers.on_exit(0, 15)
            end
            return true
        end,
        is_closing = function()
            return closing
        end,
        terminate = function()
            closing = true
        end,
    }
end
local client_id = vim.lsp.start({
    name = "fake",
    cmd = server,
    root_dir = vim.fn.getcwd(),
    capabilities = vim.lsp.protocol.make_client_capabilities(),
})
-- The client attaches to the current buffer asynchronously.
vim.wait(2000, function()
    local client = vim.lsp.get_client_by_id(client_id)
    return client ~= nil and client.attached_buffers[vim.api.nvim_get_current_buf()] ~= nil
end, 10)
"#;

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_lsp_distinguishes_no_client_from_unsupported_definition() -> TestResult
{
    let live = live("NONE").await;
    let buffer = lua(&live, "return vim.api.nvim_get_current_buf()").await;

    let none = call(
        &live.service,
        "debug_inspect_lsp",
        json!({ "connection_id": live.id, "buffer": buffer }),
    )
    .await?;
    assert!(array(&none["data"]["clients"]).is_empty());
    assert_eq!(none["data"]["definition"]["available"], json!(false));
    assert!(
        none["data"]["definition"]["basis"]
            .as_str()
            .unwrap()
            .contains("no language server client is attached")
    );
    assert_eq!(none["data"]["log"]["included"], json!(false));
    assert_eq!(none["data"]["diagnostics"]["counts"]["ERROR"], json!(0));

    lua(&live, FAKE_LSP).await;
    let attached = call(
        &live.service,
        "debug_inspect_lsp",
        json!({ "connection_id": live.id, "buffer": buffer }),
    )
    .await?;
    let clients = array(&attached["data"]["clients"]);
    assert_eq!(clients.len(), 1, "{attached}");
    assert_eq!(clients[0]["name"], json!("fake"), "{attached}");
    assert_eq!(clients[0]["attached"], json!(true));
    assert_eq!(
        clients[0]["capabilities"]["textDocument/definition"],
        json!(false)
    );
    assert_eq!(
        clients[0]["capabilities"]["textDocument/formatting"],
        json!(true)
    );
    assert_eq!(attached["data"]["attached"], json!(["fake"]));

    // A different basis: a client is attached but lacks the capability.
    assert_eq!(attached["data"]["definition"]["available"], json!(false));
    assert!(
        attached["data"]["definition"]["basis"]
            .as_str()
            .unwrap()
            .contains("do not support textDocument/definition")
    );

    // The formatter candidate is listed without formatting anything.
    let providers = array(&attached["data"]["formatters"]["providers"]);
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["name"], json!("fake"));
    assert_eq!(attached["data"]["formatters"]["duplicates"], json!(false));

    // The log is only returned when asked for.
    let with_log = call(
        &live.service,
        "debug_inspect_lsp",
        json!({ "connection_id": live.id, "buffer": buffer, "log_tail": 5 }),
    )
    .await?;
    assert_eq!(with_log["data"]["log"]["included"], json!(true));
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_treesitter_reports_missing_parser_and_language() -> TestResult {
    let live = live("NONE").await;

    lua(&live, "vim.bo.filetype = 'definitely_missing_lang'").await;
    let missing = call(
        &live.service,
        "debug_inspect_treesitter",
        json!({ "connection_id": live.id, "row": 0, "col": 0 }),
    )
    .await?;
    assert_eq!(missing["data"]["parser"]["available"], json!(false));
    assert_eq!(missing["data"]["parser"]["source"], json!("unknown"));
    let parsers = array(&missing["data"]["parsers"]);
    assert_eq!(parsers[0]["language"], json!("definitely_missing_lang"));
    assert_eq!(parsers[0]["available"], json!(false));

    lua(
        &live,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'local x = 1' }) vim.bo.filetype = 'lua'",
    )
    .await;

    // A read-only probe must not call get_parser/get_node or create a parser.
    lua(
        &live,
        "vim.treesitter.get_parser = (function(orig) return function(...) _G.__ts_parser_calls = (_G.__ts_parser_calls or 0) + 1; return orig(...) end end)(vim.treesitter.get_parser)",
    )
    .await;
    let lua_probe = call(
        &live.service,
        "debug_inspect_treesitter",
        json!({ "connection_id": live.id, "row": 0, "col": 6 }),
    )
    .await?;
    assert_eq!(lua_probe["data"]["parser"]["available"], json!(false));
    assert_eq!(lua_probe["data"]["parser"]["source"], json!("unknown"));
    assert!(
        lua_probe["data"]["parser"]["basis"]
            .as_str()
            .unwrap()
            .contains("never creates")
    );
    let highlight_probe = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 0, "col": 6 }),
    )
    .await?;
    assert_eq!(
        highlight_probe["data"]["treesitter"]["available"],
        json!(false)
    );
    let counters = lua(
        &live,
        "return { calls = _G.__ts_parser_calls or 0, active = vim.treesitter.highlighter.active[0] ~= nil }",
    )
    .await;
    assert_eq!(
        counters["calls"],
        json!(0),
        "probes must not create a parser"
    );
    assert_eq!(counters["active"], json!(false));

    // Once a real parser and highlighter are attached, the probe reports it.
    lua(&live, "vim.treesitter.start(0, 'lua')").await;
    let lua_data = call(
        &live.service,
        "debug_inspect_treesitter",
        json!({ "connection_id": live.id, "row": 0, "col": 6 }),
    )
    .await?;
    assert_eq!(lua_data["data"]["parser"]["available"], json!(true));
    assert_eq!(lua_data["data"]["parser"]["language"], json!("lua"));
    assert_eq!(lua_data["data"]["node"]["type"], json!("identifier"));
    assert!(
        !array(&lua_data["data"]["captures"]).is_empty(),
        "{lua_data}"
    );

    let outside = call(
        &live.service,
        "debug_inspect_treesitter",
        json!({ "connection_id": live.id, "row": 99, "col": 0 }),
    )
    .await;
    assert!(outside.unwrap_err().contains("outside the buffer"));
    Ok(())
}

// =============================================================================
// U11: highlights
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_highlight_uses_byte_columns_and_lists_layers() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, { '中文 abc' }) \
         vim.api.nvim_set_hl(0, 'DbgA', { link = 'DbgB' }) \
         vim.api.nvim_set_hl(0, 'DbgB', { fg = '#ff0000' }) \
         vim.api.nvim_set_hl(0, 'DbgX', { link = 'DbgY' }) \
         vim.api.nvim_set_hl(0, 'DbgY', { link = 'DbgX' }) \
         vim.api.nvim_buf_set_extmark(0, vim.api.nvim_create_namespace('dbg'), 0, 0, { \
             end_row = 0, end_col = 3, hl_group = 'DbgA', priority = 200 }) \
         vim.api.nvim_buf_set_extmark(0, vim.api.nvim_create_namespace('dbg'), 0, 7, { \
             end_row = 0, end_col = 10, hl_group = 'DbgX', priority = 150 }) \
         vim.wo.winhighlight = 'Normal:DbgB'",
    )
    .await;

    // Byte column 4 is the letter `a` after two three-byte characters.
    let at_a = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 0, "col": 4 }),
    )
    .await?;
    assert_eq!(at_a["data"]["position"]["col"], json!(4));
    assert!(array(&at_a["data"]["layers"]).is_empty());
    assert_eq!(at_a["data"]["final"]["source"], json!("unknown"));
    assert_eq!(
        at_a["data"]["windows"][0]["winhighlight"],
        json!("Normal:DbgB")
    );

    let at_cjk = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 0, "col": 0 }),
    )
    .await?;
    let layers = array(&at_cjk["data"]["layers"]);
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0]["kind"], json!("extmark"));
    assert_eq!(layers[0]["namespace"], json!("dbg"));
    assert_eq!(layers[0]["hl_group"], json!("DbgA"));
    assert_eq!(layers[0]["priority"], json!(200));
    assert_eq!(at_cjk["data"]["final"]["layer"], json!("extmark"));
    assert_eq!(at_cjk["data"]["final"]["source"], json!("inferred"));

    let definitions = array(&at_cjk["data"]["definitions"]);
    let linked = find(definitions, |d| d["group"] == json!("DbgA"));
    assert_eq!(linked["links_to"], json!("DbgB"));
    assert_eq!(linked["definition"]["fg"], json!(16711680));

    // A link cycle is followed within bounds and reported.
    let at_end = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 0, "col": 8 }),
    )
    .await?;
    let cyclic = find(array(&at_end["data"]["definitions"]), |d| {
        d["group"] == json!("DbgX")
    });
    assert_eq!(cyclic["cycle"], json!(true));
    assert!(array(&cyclic["chain"]).len() <= 3);

    // Changing the link changes only that definition.
    lua(&live, "vim.api.nvim_set_hl(0, 'DbgA', { link = 'DbgX' })").await;
    let relinked = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 0, "col": 0 }),
    )
    .await?;
    let relinked_def = find(array(&relinked["data"]["definitions"]), |d| {
        d["group"] == json!("DbgA")
    });
    assert_eq!(relinked_def["links_to"], json!("DbgX"));

    // Out-of-range positions are refused, not clamped.
    let outside = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 0, "col": 40 }),
    )
    .await;
    assert!(outside.unwrap_err().contains("outside line"));
    let outside_row = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 5, "col": 0 }),
    )
    .await;
    assert!(outside_row.unwrap_err().contains("outside the buffer"));
    Ok(())
}

// =============================================================================
// U5: session ownership over HTTP
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_http_sessions_keep_debug_records_private() -> TestResult {
    use crate::server::integration_tests::{
        http_post, parse_sse_events, setup_http_server_with_nvim,
    };

    let port = PORT_BASE + 201;
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let (_server_handle, _nvim_guard, connection_id) = setup_http_server_with_nvim(port).await?;
    let client = reqwest::Client::new();

    async fn open_session(client: &reqwest::Client, url: &str) -> Result<String, String> {
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
        let response = http_post(client, url, init.to_string())
            .await
            .map_err(|e| e.to_string())?;
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
            .map(str::to_string)
            .ok_or("missing session id")?;
        let _ = client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", &session)
            .body(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string())
            .send()
            .await;
        Ok(session)
    }

    async fn tool(
        client: &reqwest::Client,
        url: &str,
        session: &str,
        name: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        })
        .to_string();
        let response = client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("mcp-session-id", session)
            .body(body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let text = response.text().await.map_err(|e| e.to_string())?;
        for event in parse_sse_events(&text) {
            for line in event.lines() {
                if let Some(data) = line
                    .strip_prefix("data: ")
                    .filter(|data| !data.trim().is_empty())
                {
                    let message: Value = serde_json::from_str(data).map_err(|e| e.to_string())?;
                    if message.get("error").is_some() {
                        return Err(message["error"].to_string());
                    }
                    let content = &message["result"]["content"][0]["text"];
                    if let Some(text) = content.as_str() {
                        return serde_json::from_str(text).map_err(|e| e.to_string());
                    }
                }
            }
        }
        Err(format!("no answer for {name}: {text}"))
    }

    let session_a = open_session(&client, &mcp_url).await?;
    let session_b = open_session(&client, &mcp_url).await?;

    // Session A records a snapshot and starts a trace on the shared target.
    let created = tool(
        &client,
        &mcp_url,
        &session_a,
        "debug_snapshot",
        json!({ "action": "create", "connection_id": connection_id, "sections": ["options"] }),
    )
    .await?;
    let snapshot_id = created["data"]["snapshot"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let traced = tool(
        &client,
        &mcp_url,
        &session_a,
        "debug_trace",
        json!({ "connection_id": connection_id, "action": "start", "events": ["BufWritePre"] }),
    )
    .await?;
    let trace_id = traced["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Session B shares the connection but not the records.
    let environment = tool(
        &client,
        &mcp_url,
        &session_b,
        "debug_get_environment",
        json!({ "connection_id": connection_id }),
    )
    .await?;
    assert!(environment["data"]["pid"].as_u64().is_some());

    let list_b = tool(
        &client,
        &mcp_url,
        &session_b,
        "debug_snapshot",
        json!({ "action": "list" }),
    )
    .await?;
    assert!(array(&list_b["data"]["snapshots"]).is_empty());
    let delete_b = tool(
        &client,
        &mcp_url,
        &session_b,
        "debug_snapshot",
        json!({ "action": "delete", "snapshot_id": snapshot_id }),
    )
    .await?;
    assert_eq!(delete_b["data"]["deleted"], json!(false));
    let trace_b = tool(
        &client,
        &mcp_url,
        &session_b,
        "debug_trace",
        json!({ "connection_id": connection_id, "action": "get", "trace_id": trace_id }),
    )
    .await;
    assert!(trace_b.unwrap_err().contains("unknown trace"));

    // Session A still reads its own records, also when the session is resumed.
    let list_a = tool(
        &client,
        &mcp_url,
        &session_a,
        "debug_snapshot",
        json!({ "action": "list" }),
    )
    .await?;
    assert_eq!(array(&list_a["data"]["snapshots"]).len(), 1);
    let trace_a = tool(
        &client,
        &mcp_url,
        &session_a,
        "debug_trace",
        json!({ "connection_id": connection_id, "action": "get", "trace_id": trace_id }),
    )
    .await?;
    assert_eq!(trace_a["data"]["trace"]["state"], json!("active"));
    Ok(())
}

/// Run Lua on a connection of a shared service and return the JSON value.
async fn lua_on(service: &Mcp, connection_id: &str, code: &str) -> Value {
    let answer = call(
        service,
        "exec_lua",
        json!({ "connection_id": connection_id, "code": code, "format": "json" }),
    )
    .await
    .expect("exec_lua");
    answer["result"].clone()
}

// =============================================================================
// Review follow-up integration tests
// =============================================================================

#[tokio::test]
#[traced_test]
async fn test_debug_trace_stop_retention_invalid_events_and_truncated_data() -> TestResult {
    let live = live("NONE").await;

    // Only known events are accepted.
    let bad = call(
        &live.service,
        "debug_trace",
        json!({
            "connection_id": live.id,
            "action": "start",
            "events": ["NotARealNeovimEvent"]
        }),
    )
    .await
    .unwrap_err();
    assert!(bad.contains("unknown or invalid event"), "{bad}");

    let started = call(
        &live.service,
        "debug_trace",
        json!({
            "connection_id": live.id,
            "action": "start",
            "events": ["User"],
            "user_pattern": "Big",
            "retention_ms": 1000
        }),
    )
    .await?;
    let trace_id = started["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(started["data"]["trace"]["retention_ms"], json!(1000));

    lua(
        &live,
        "vim.api.nvim_exec_autocmds('User', { pattern = 'Big', data = { blob = string.rep('x', 5000) } })",
    )
    .await;
    let page = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": trace_id }),
    )
    .await?;
    let data = page["data"]["events"][0]["data"].as_str().unwrap();
    assert!(data.contains("truncated"), "{data}");
    assert!(
        data.len() < 2000,
        "event data was not bounded: {}",
        data.len()
    );

    // Stopping freezes the record; it stays readable until retention ends.
    let stopped = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "stop", "trace_id": trace_id }),
    )
    .await?;
    assert_eq!(stopped["data"]["stopped"]["retention_ms"], json!(1000));
    let frozen = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": trace_id }),
    )
    .await?;
    assert_eq!(array(&frozen["data"]["events"]).len(), 1);

    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let expired = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": trace_id }),
    )
    .await?;
    assert_eq!(expired["data"]["known"], json!(false), "{expired}");
    assert_eq!(expired["data"]["retained"], json!(false), "{expired}");
    assert!(array(&expired["data"]["events"]).is_empty());
    let store_empty = lua(
        &live,
        &format!("return rawget(_G, '__nvim_mcp_debug_traces') and rawget(_G, '__nvim_mcp_debug_traces')['{trace_id}'] == nil"),
    )
    .await;
    assert_eq!(store_empty, json!(true));
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_trace_is_cleared_on_disconnect_across_sessions() -> TestResult {
    let _lock = test_lock();
    let ipc = generate_random_ipc_path();
    let _nvim = start_nvim(&ipc, "NONE").await;
    let service = mcp_service().await;
    let id = connect(&service, &ipc).await;
    let started = call(
        &service,
        "debug_trace",
        json!({
            "connection_id": id,
            "action": "start",
            "events": ["BufWritePre"]
        }),
    )
    .await?;
    let trace_id = started["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    call(&service, "disconnect", json!({ "connection_id": id })).await?;

    // Reconnect to the same instance: the observer data was cleared.
    let reconnected = connect(&service, &ipc).await;
    let answer = call(
        &service,
        "exec_lua",
        json!({
            "connection_id": reconnected,
            "code": format!("return rawget(_G, '__nvim_mcp_debug_traces') and rawget(_G, '__nvim_mcp_debug_traces')['{trace_id}'] == nil"),
            "format": "json"
        }),
    )
    .await?;
    assert_eq!(answer["result"], json!(true));
    service.cancel().await?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_lsp_reads_only_the_log_tail() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        "local p = vim.lsp.get_log_path() \
         vim.fn.mkdir(vim.fn.fnamemodify(p, ':h'), 'p') \
         local f = assert(io.open(p, 'w')) \
         for i = 1, 5000 do f:write(('line %04d %s\\n'):format(i, string.rep('x', 200))) end \
         f:close()",
    )
    .await;
    let answer = call(
        &live.service,
        "debug_inspect_lsp",
        json!({ "connection_id": live.id, "log_tail": 5 }),
    )
    .await?;
    let log = &answer["data"]["log"];
    assert_eq!(log["available"], json!(true), "{answer}");
    let lines = array(&log["lines"]);
    assert_eq!(lines.len(), 5);
    assert!(lines[4].as_str().unwrap().starts_with("line 5000"));
    assert!(!array(&answer["warnings"]).is_empty());
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_debug_inspect_keymap_reports_candidate_limit_warning() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        "vim.keymap.set('n', 'gd', '<Cmd>echo 1<CR>') \
         for i = 1, 25 do \
           local b = vim.api.nvim_create_buf(false, true) \
           vim.api.nvim_buf_set_name(b, 'buf' .. i) \
           vim.api.nvim_buf_call(b, function() vim.keymap.set('n', 'gd', '<Cmd>echo 2<CR>', { buffer = true }) end) \
         end",
    )
    .await;
    let answer = call(
        &live.service,
        "debug_inspect_keymap",
        json!({ "connection_id": live.id, "mode": "n", "lhs": "gd" }),
    )
    .await?;
    assert_eq!(array(&answer["data"]["candidates"]).len(), 20);
    let warnings = array(&answer["warnings"]);
    assert!(
        warnings.iter().any(|w| w
            .as_str()
            .unwrap_or("")
            .contains("candidate list was limited")),
        "{warnings:?}"
    );
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn test_http_session_close_releases_sandbox_and_bisect_jobs() -> TestResult {
    use crate::server::integration_tests::{
        http_post, parse_sse_events, setup_http_server_with_nvim,
    };

    let port = PORT_BASE + 202;
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let (_server_handle, _nvim_guard, _connection_id) = setup_http_server_with_nvim(port).await?;
    let client = reqwest::Client::new();

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
    let response = http_post(&client, &mcp_url, init.to_string())
        .await
        .map_err(|e| e.to_string())?;
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .ok_or("missing session id")?;
    let _ = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session)
        .body(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string())
        .send()
        .await;

    let body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "debug_sandbox",
            "arguments": { "action": "create", "mode": "clean" }
        }
    })
    .to_string();
    let response = client
        .post(&mcp_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("mcp-session-id", &session)
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let text = response.text().await.map_err(|e| e.to_string())?;
    let mut created: Option<Value> = None;
    for event in parse_sse_events(&text) {
        for line in event.lines() {
            if let Some(data) = line.strip_prefix("data: ").filter(|d| !d.trim().is_empty()) {
                let message: Value = serde_json::from_str(data).map_err(|e| e.to_string())?;
                let content = &message["result"]["content"][0]["text"];
                if let Some(text) = content.as_str() {
                    created = Some(serde_json::from_str(text).map_err(|e| e.to_string())?);
                }
            }
        }
    }
    let created = created.expect("sandbox create response");
    let pid = created["data"]["pid"].as_u64().unwrap() as u32;
    let root = created["data"]["private_root"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        process_exists(pid)?,
        "sandbox must be running before session close"
    );

    // Close the HTTP session.
    let deleted = client
        .delete(&mcp_url)
        .header("mcp-session-id", &session)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    assert!(
        deleted.status().is_success() || deleted.status().as_u16() == 405,
        "unexpected session delete status: {}",
        deleted.status()
    );

    // Drop the test server task as well if DELETE is not implemented by the
    // transport; either way the owning session must release the child.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if !process_exists(pid).unwrap_or(true) && !std::path::Path::new(&root).exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| "HTTP session close did not release the sandbox".to_string())?;
    Ok(())
}
#[tokio::test]
#[traced_test]
async fn test_debug_trace_stop_handles_expiry_retention_and_clear() -> TestResult {
    let live = live("NONE").await;

    // 1. Active stop succeeds and freezes the record.
    let started = call(
        &live.service,
        "debug_trace",
        json!({
            "connection_id": live.id,
            "action": "start",
            "events": ["User"],
            "duration_ms": 30000,
            "retention_ms": 1000
        }),
    )
    .await?;
    let active_id = started["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let stopped = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "stop", "trace_id": active_id }),
    )
    .await?;
    assert_eq!(stopped["data"]["stopped"]["stopped"], json!(true));
    assert_eq!(stopped["data"]["trace"]["state"], json!("stopped"));

    // 2. Repeating stop reports that it was already stopped, never success.
    let repeated = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "stop", "trace_id": active_id }),
    )
    .await?;
    assert_eq!(repeated["data"]["stopped"], json!(false));
    assert_eq!(repeated["data"]["trace"]["state"], json!("stopped"));
    assert!(
        array(&repeated["warnings"]).iter().any(|warning| warning
            .as_str()
            .unwrap_or_default()
            .contains("already stopped")),
        "{repeated}"
    );

    // 3. Retention ends: get marks the record expired and a later stop does
    // not claim success.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let after_retention = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": active_id }),
    )
    .await?;
    assert_eq!(after_retention["data"]["known"], json!(false));
    assert_eq!(after_retention["data"]["retained"], json!(false));
    assert_eq!(after_retention["data"]["trace"]["state"], json!("expired"));
    let stop_expired = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "stop", "trace_id": active_id }),
    )
    .await?;
    assert_eq!(stop_expired["data"]["stopped"], json!(false));
    assert_eq!(stop_expired["data"]["trace"]["state"], json!("expired"));
    assert!(
        array(&stop_expired["warnings"])
            .iter()
            .any(|warning| warning
                .as_str()
                .unwrap_or_default()
                .contains("already expired")),
        "{stop_expired}"
    );

    // 4. Natural expiration: the target record disappears on its own before
    // stop. Stop must report failure with a reason and mark expired.
    let brief = call(
        &live.service,
        "debug_trace",
        json!({
            "connection_id": live.id,
            "action": "start",
            "events": ["User"],
            "duration_ms": 1000
        }),
    )
    .await?;
    let brief_id = brief["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
    let lost = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "stop", "trace_id": brief_id }),
    )
    .await?;
    assert_eq!(lost["data"]["stopped"]["known"], json!(false));
    assert_eq!(lost["data"]["stopped"]["stopped"], json!(false));
    assert_eq!(
        lost["data"]["trace"]["state"],
        json!("expired"),
        "target record loss must not be recorded as stopped: {lost}"
    );
    assert!(
        array(&lost["warnings"]).iter().any(|warning| {
            let text = warning.as_str().unwrap_or_default();
            text.contains("was not stopped") && text.contains("no longer available")
        }),
        "loss reason missing: {lost}"
    );

    // 5. Clear removes an active trace locally and on the target.
    let clear_trace = call(
        &live.service,
        "debug_trace",
        json!({
            "connection_id": live.id,
            "action": "start",
            "events": ["User"],
            "duration_ms": 30000
        }),
    )
    .await?;
    let clear_id = clear_trace["data"]["trace"]["trace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let cleared = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "clear", "trace_id": clear_id }),
    )
    .await?;
    assert_eq!(cleared["data"]["cleared"], json!(true));
    let gone = call(
        &live.service,
        "debug_trace",
        json!({ "connection_id": live.id, "action": "get", "trace_id": clear_id }),
    )
    .await;
    assert!(gone.unwrap_err().contains("unknown trace"));
    Ok(())
}

// =============================================================================
// Theme inspection (U1)
// =============================================================================

#[tokio::test]
#[traced_test]
async fn theme_inspect_cursor_reports_pinned_window_coordinates_and_colors() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        r#"
        vim.g.colors_name = "demo-theme"
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { "中abc" })
        vim.api.nvim_set_hl(0, "DemoColor", { fg = 0xff0000, bold = true })
        vim.api.nvim_set_hl(0, "DemoWord", { link = "DemoColor" })
        vim.api.nvim_set_hl(0, "MappedWord", { link = "DemoColor" })
        local ns = vim.api.nvim_create_namespace("theme_u1")
        vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {
            end_row = 0,
            end_col = 4,
            hl_group = "DemoWord",
            priority = 50,
        })
        vim.wo[0].winhighlight = "DemoWord:MappedWord"
        vim.cmd("split")
        local wins = vim.api.nvim_tabpage_list_wins(0)
        for _, win in ipairs(wins) do
            if win == vim.api.nvim_get_current_win() then
                vim.api.nvim_win_set_cursor(win, { 1, 3 })
            else
                vim.api.nvim_win_set_cursor(win, { 1, 0 })
            end
        end
        return vim.api.nvim_get_current_win()
        "#,
    )
    .await;
    let before = lua(
        &live,
        "return { win = vim.api.nvim_get_current_win(), buf = vim.api.nvim_get_current_buf(), cursor = vim.api.nvim_win_get_cursor(0), wins = vim.api.nvim_tabpage_list_wins(0) }",
    )
    .await;
    let current_win = before["win"].as_u64().expect("current window");

    let result = call(
        &live.service,
        "theme_inspect_cursor",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert_eq!(result["data"]["theme"]["name"], json!("demo-theme"));
    assert_eq!(result["data"]["window"]["id"], json!(current_win));
    assert_eq!(
        result["data"]["window"]["mapping"]["DemoWord"],
        json!("MappedWord")
    );
    assert_eq!(result["data"]["cursor"]["buffer_position"]["row"], json!(0));
    assert_eq!(result["data"]["cursor"]["buffer_position"]["col"], json!(3));
    assert_eq!(
        result["data"]["cursor"]["buffer_position"]["char"],
        json!("a")
    );
    assert_eq!(
        result["data"]["cursor"]["buffer_position"]["word"],
        json!("中abc")
    );
    assert_eq!(result["data"]["cursor"]["screen_available"], json!(false));
    assert_eq!(result["data"]["cursor"]["screen_position"], Value::Null);
    assert!(
        result["data"]["cursor"]["screen_basis"]
            .as_str()
            .unwrap_or_default()
            .contains("no UI"),
        "{result}"
    );

    let definitions = array(&result["data"]["definitions"]);
    let demo = find(definitions, |item| item["group"] == json!("DemoWord"));
    assert_eq!(demo["known"], json!(true));
    assert_eq!(demo["chain"], json!(["DemoWord", "DemoColor"]));
    assert_eq!(demo["definition"]["fg"], json!("#FF0000"));
    assert_eq!(demo["definition"]["bold"], json!(true));
    assert_eq!(demo["definition"]["bg"], Value::Null);
    assert_eq!(demo["display"]["foreground"]["color"], json!("#FF0000"));
    let mapped = find(definitions, |item| item["group"] == json!("MappedWord"));
    assert_eq!(mapped["chain"], json!(["MappedWord", "DemoColor"]));

    assert_eq!(
        result["data"]["resolved"]["foreground"]["color"],
        json!("#FF0000")
    );
    assert_eq!(
        result["data"]["resolved"]["foreground"]["source"],
        json!("inferred")
    );
    assert!(
        array(&result["warnings"])
            .iter()
            .any(|warning| warning.as_str().unwrap_or_default().contains("treesitter")),
        "missing parser must be reported: {result}"
    );

    let after = lua(
        &live,
        "return { win = vim.api.nvim_get_current_win(), buf = vim.api.nvim_get_current_buf(), cursor = vim.api.nvim_win_get_cursor(0), wins = vim.api.nvim_tabpage_list_wins(0) }",
    )
    .await;
    assert_eq!(
        before, after,
        "theme_inspect_cursor must not move the cursor"
    );

    // Querying a missing group during inspection must not create it.
    lua(
        &live,
        r#"
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { "x" })
        vim.api.nvim_win_set_cursor(0, { 1, 0 })
        vim.api.nvim_win_set_hl_ns(0, 0)
        local ns = vim.api.nvim_create_namespace("theme_u1_missing")
        vim.api.nvim_buf_clear_namespace(0, vim.api.nvim_get_namespaces()["theme_u1"], 0, -1)
        vim.wo[0].winhighlight = ""
        vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {
            end_row = 0,
            end_col = 1,
            hl_group = "ThemeNeverDefined",
            priority = 50,
        })
        "#,
    )
    .await;
    let missing = call(
        &live.service,
        "theme_inspect_cursor",
        json!({ "connection_id": live.id }),
    )
    .await?;
    let missing_def = find(array(&missing["data"]["definitions"]), |item| {
        item["group"] == json!("ThemeNeverDefined")
    });
    assert_eq!(missing_def["known"], json!(false));
    assert!(
        missing_def["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("not defined"),
        "{missing_def}"
    );
    let created = lua(
        &live,
        "return vim.api.nvim_get_hl(0, {})['ThemeNeverDefined'] ~= nil",
    )
    .await;
    assert_eq!(
        created,
        json!(false),
        "queries must not create highlight groups"
    );
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_inspect_cursor_handles_empty_tabs_combining_and_missing_parser() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        r#"
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { "", "a\tb", "e\u{0301}x" })
        "#,
    )
    .await;

    // Empty line: usable position fields with empty character and word.
    let empty = call(
        &live.service,
        "theme_inspect_cursor",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert_eq!(empty["data"]["cursor"]["buffer_position"]["row"], json!(0));
    assert_eq!(empty["data"]["cursor"]["buffer_position"]["col"], json!(0));
    assert_eq!(
        empty["data"]["cursor"]["buffer_position"]["char"],
        json!("")
    );
    assert_eq!(
        empty["data"]["cursor"]["buffer_position"]["word"],
        json!("")
    );
    assert_eq!(empty["data"]["cursor"]["screen_position"], Value::Null);
    assert!(
        empty["data"]["layers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|layer| layer["kind"] == json!("treesitter") && layer["available"] == json!(false)),
        "{empty}"
    );

    // Tab byte column 1 is the tab character; column 2 is `b`.
    lua(&live, "vim.api.nvim_win_set_cursor(0, { 2, 1 })").await;
    let tab = call(
        &live.service,
        "theme_inspect_cursor",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert_eq!(tab["data"]["cursor"]["buffer_position"]["row"], json!(1));
    assert_eq!(tab["data"]["cursor"]["buffer_position"]["col"], json!(1));
    assert_eq!(
        tab["data"]["cursor"]["buffer_position"]["char"],
        json!("\t")
    );

    // Combining mark follows the base character in byte columns.
    lua(&live, "vim.api.nvim_win_set_cursor(0, { 3, 3 })").await;
    let combining = call(
        &live.service,
        "theme_inspect_cursor",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert_eq!(
        combining["data"]["cursor"]["buffer_position"]["row"],
        json!(2)
    );
    assert_eq!(
        combining["data"]["cursor"]["buffer_position"]["col"],
        json!(3)
    );
    assert_eq!(
        combining["data"]["cursor"]["buffer_position"]["char"],
        json!("x")
    );
    assert_eq!(
        combining["data"]["cursor"]["buffer_position"]["word"],
        json!("e\u{301}x")
    );
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_inspect_cursor_keeps_conflicting_equal_priority_candidates() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        r#"
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { "x" })
        vim.api.nvim_set_hl(0, "ConflictRed", { fg = 0xff0000 })
        vim.api.nvim_set_hl(0, "ConflictGreen", { fg = 0x00ff00 })
        local a = vim.api.nvim_create_namespace("theme_conflict_a")
        local b = vim.api.nvim_create_namespace("theme_conflict_b")
        vim.api.nvim_buf_set_extmark(0, a, 0, 0, {
            end_row = 0,
            end_col = 1,
            hl_group = "ConflictRed",
            priority = 50,
        })
        vim.api.nvim_buf_set_extmark(0, b, 0, 0, {
            end_row = 0,
            end_col = 1,
            hl_group = "ConflictGreen",
            priority = 50,
        })
        vim.api.nvim_win_set_cursor(0, { 1, 0 })
        "#,
    )
    .await;
    let result = call(
        &live.service,
        "theme_inspect_cursor",
        json!({ "connection_id": live.id }),
    )
    .await?;
    let foreground = &result["data"]["resolved"]["foreground"];
    assert_eq!(foreground["source"], json!("unknown"));
    assert_eq!(foreground["color"], Value::Null);
    let candidates = foreground["candidates"].as_array().expect("candidates");
    let groups: Vec<&str> = candidates
        .iter()
        .filter_map(|item| item["group"].as_str())
        .collect();
    assert!(groups.contains(&"ConflictRed"), "{foreground}");
    assert!(groups.contains(&"ConflictGreen"), "{foreground}");
    let colors: Vec<&str> = candidates
        .iter()
        .filter_map(|item| item["color"].as_str())
        .collect();
    assert!(colors.contains(&"#FF0000"), "{foreground}");
    assert!(colors.contains(&"#00FF00"), "{foreground}");
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_inspect_cursor_rejects_disconnected_and_old_probe_still_works() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        "vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'hello' })",
    )
    .await;
    let highlight = call(
        &live.service,
        "debug_inspect_highlight",
        json!({ "connection_id": live.id, "row": 0, "col": 1 }),
    )
    .await?;
    assert_eq!(highlight["data"]["position"]["row"], json!(0));
    assert_eq!(highlight["data"]["position"]["col"], json!(1));

    let disconnect = call(
        &live.service,
        "disconnect",
        json!({ "connection_id": live.id }),
    )
    .await?;
    assert!(
        disconnect["status"].is_string()
            || disconnect["disconnected"].is_boolean()
            || disconnect.is_object()
    );
    let error = call(
        &live.service,
        "theme_inspect_cursor",
        json!({ "connection_id": live.id }),
    )
    .await
    .expect_err("disconnected connection must be rejected");
    assert!(
        error.message.contains("not found")
            || error.message.contains("stale")
            || error.message.contains("No Neovim connection"),
        "{error}"
    );
    Ok(())
}

// =============================================================================
// Theme highlight resolution and palette (U2)
// =============================================================================

#[tokio::test]
#[traced_test]
async fn theme_get_highlight_resolves_aliases_missing_and_keeps_group_set() -> TestResult {
    let live = live("NONE").await;
    let before = lua(
        &live,
        r#"
        vim.api.nvim_set_hl(0, "BatchAlias", { link = "BatchTarget" })
        vim.api.nvim_set_hl(0, "BatchTarget", { fg = 0x000000, bold = true })
        vim.api.nvim_set_hl(0, "BatchSelf", { link = "BatchSelf" })
        for index = 0, 17 do
            local target = index == 17 and "BatchTarget" or ("BatchDeep" .. (index + 1))
            vim.api.nvim_set_hl(0, "BatchDeep" .. index, { link = target })
        end
        vim.api.nvim_set_hl(0, "BatchTransparent", { fg = 0x112233, bg = "NONE" })
        vim.api.nvim_set_hl(0, "BatchCtermOnly", { ctermfg = 2 })
        local names = {}
        for name in pairs(vim.api.nvim_get_hl(0, {})) do
            table.insert(names, name)
        end
        table.sort(names)
        return names
        "#,
    )
    .await;
    let names = [
        "BatchAlias",
        "BatchTarget",
        "BatchMissing",
        "BatchSelf",
        "BatchDeep0",
        "BatchTransparent",
        "BatchCtermOnly",
    ];
    let result = call(
        &live.service,
        "theme_get_highlight",
        json!({ "connection_id": live.id, "names": names }),
    )
    .await?;
    let groups = array(&result["data"]["groups"]);
    assert_eq!(groups.len(), names.len());

    let alias = find(groups, |item| item["group"] == json!("BatchAlias"));
    assert_eq!(alias["known"], json!(true));
    assert_eq!(alias["chain"], json!(["BatchAlias", "BatchTarget"]));
    assert_eq!(alias["link"], json!("BatchTarget"));
    assert_eq!(alias["definition"]["fg"], json!("#000000"));
    assert_eq!(alias["definition"]["bold"], json!(true));
    assert_eq!(alias["definition"]["bg"], Value::Null);
    assert_eq!(alias["raw"]["fg"], json!(0));
    assert_eq!(alias["raw"]["bold"], json!(true));
    assert_eq!(alias["display"]["foreground"]["color"], json!("#000000"));
    assert_eq!(alias["display"]["foreground"]["source"], json!("observed"));

    let missing = find(groups, |item| item["group"] == json!("BatchMissing"));
    assert_eq!(missing["known"], json!(false));
    assert_eq!(missing["exists"], json!(false));
    assert!(
        missing["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("not defined"),
        "{missing}"
    );

    let cycle = find(groups, |item| item["group"] == json!("BatchSelf"));
    assert_eq!(cycle["known"], json!(false));
    assert_eq!(cycle["cycle"], json!(true));
    assert_eq!(cycle["chain"], json!(["BatchSelf", "BatchSelf"]));
    assert!(
        cycle["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("cycle"),
        "{cycle}"
    );

    let deep = find(groups, |item| item["group"] == json!("BatchDeep0"));
    assert_eq!(deep["known"], json!(false));
    assert_eq!(deep["truncated"], json!(true));
    assert_eq!(deep["cycle"], json!(false));
    assert!(
        deep["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("exceeds 16 levels"),
        "{deep}"
    );

    let transparent = find(groups, |item| item["group"] == json!("BatchTransparent"));
    assert_eq!(transparent["known"], json!(true));
    assert_eq!(transparent["definition"]["fg"], json!("#112233"));
    assert_eq!(transparent["definition"]["bg"], Value::Null);
    assert_eq!(
        transparent["display"]["background"]["source"],
        json!("default")
    );
    assert!(
        transparent["display"]["background"]["basis"]
            .as_str()
            .unwrap_or_default()
            .contains("Normal"),
        "{transparent}"
    );

    let cterm = find(groups, |item| item["group"] == json!("BatchCtermOnly"));
    assert_eq!(cterm["known"], json!(true));
    assert_eq!(cterm["definition"]["fg"], Value::Null);
    assert_eq!(cterm["definition"]["cterm_fg"], json!(2));
    assert_eq!(cterm["raw"]["ctermfg"], json!(2));
    assert_eq!(cterm["display"]["foreground"]["source"], json!("default"));

    let after = lua(
        &live,
        r#"
        local names = {}
        for name in pairs(vim.api.nvim_get_hl(0, {})) do
            table.insert(names, name)
        end
        table.sort(names)
        return names
        "#,
    )
    .await;
    assert_eq!(before, after, "highlight queries must not create groups");
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_get_palette_dedups_colors_and_distinguishes_links() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        r#"
        vim.api.nvim_set_hl(0, "SharedRed", { fg = 0xff0000, bg = 0xff0000, sp = 0xff0000, bold = true })
        vim.api.nvim_set_hl(0, "RedAlias", { link = "SharedRed" })
        vim.api.nvim_set_hl(0, "SameRedIndependent", { fg = 0xff0000 })
        vim.api.nvim_set_hl(0, "TransparentBgGroup", { fg = 0x112233, bg = "NONE" })
        vim.api.nvim_set_hl(0, "CtermOnlyGroup", { ctermfg = 2 })
        "#,
    )
    .await;
    let mut entries = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0usize;
    loop {
        let mut arguments = json!({ "connection_id": live.id, "limit": 200 });
        if let Some(token) = &cursor {
            arguments["cursor"] = json!(token);
        }
        let page = call(&live.service, "theme_get_palette", arguments).await?;
        pages += 1;
        assert!(pages < 100, "palette traversal did not terminate");
        entries.extend(array(&page["data"]["palette"]).iter().cloned());
        cursor = page["page"]["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }

    let red = find(&entries, |entry| {
        entry["kind"] == json!("rgb")
            && entry["color"] == json!("#FF0000")
            && entry["direct_groups"]
                .as_array()
                .is_some_and(|groups| groups.contains(&json!("SharedRed")))
    });
    for role in ["foreground", "background", "special"] {
        let direct = red["usages"][role]["direct"].as_array().expect("direct");
        assert!(
            direct
                .iter()
                .any(|item| item["group"] == json!("SharedRed") && item["role"] == json!(role)),
            "SharedRed must be listed under {role}: {red}"
        );
        let aliases = red["usages"][role]["aliases"].as_array().expect("aliases");
        assert!(
            aliases
                .iter()
                .any(|item| item["group"] == json!("RedAlias")),
            "RedAlias must be a dependency under {role}: {red}"
        );
        assert!(
            !aliases
                .iter()
                .any(|item| item["group"] == json!("SameRedIndependent")),
            "same-color independent group must not appear as a link dependency: {red}"
        );
    }
    let linked = red["linked_groups"]
        .as_array()
        .expect("linked groups")
        .iter()
        .filter_map(|item| item["group"].as_str())
        .collect::<Vec<_>>();
    assert!(linked.contains(&"RedAlias"), "{red}");
    assert!(!linked.contains(&"SameRedIndependent"), "{red}");
    let direct_groups = red["direct_groups"]
        .as_array()
        .expect("direct groups")
        .iter()
        .filter_map(|item| item.as_str())
        .collect::<Vec<_>>();
    assert!(direct_groups.contains(&"SharedRed"), "{red}");
    assert!(direct_groups.contains(&"SameRedIndependent"), "{red}");
    assert!(
        direct_groups.windows(2).all(|pair| pair[0] <= pair[1]),
        "direct groups must be sorted: {red}"
    );

    // Transparent background is explicit and never invents a background HEX.
    let transparent = find(&entries, |entry| {
        entry["kind"] == json!("rgb")
            && entry["direct_groups"]
                .as_array()
                .is_some_and(|groups| groups.contains(&json!("TransparentBgGroup")))
    });
    assert_eq!(transparent["color"], json!("#112233"));
    assert!(
        !transparent["usages"]["background"]["direct"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["group"] == json!("TransparentBgGroup")),
        "{transparent}"
    );
    let ref_item = find(
        transparent["usages"]["foreground"]["direct"]
            .as_array()
            .unwrap(),
        |item| item["group"] == json!("TransparentBgGroup"),
    );
    assert_eq!(ref_item["background_defined"], json!(false));
    assert!(
        ref_item["background_note"]
            .as_str()
            .unwrap_or_default()
            .contains("transparent"),
        "{ref_item}"
    );

    // Terminal-only colors stay in cterm index records with no invented RGB.
    let cterm = find(&entries, |entry| {
        entry["kind"] == json!("cterm_index") && entry["cterm_index"] == json!(2)
    });
    assert_eq!(cterm["color"], Value::Null);
    assert!(
        cterm["usages"]["foreground"]["direct"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["group"] == json!("CtermOnlyGroup")),
        "{cterm}"
    );
    assert!(
        !entries.iter().any(|entry| entry["kind"] == json!("rgb")
            && entry["direct_groups"]
                .as_array()
                .is_some_and(|groups| groups.contains(&json!("CtermOnlyGroup")))),
        "cterm-only group must not be assigned an RGB entry"
    );

    // RGB entries are sorted by color, followed by cterm indices and unresolved links.
    let rgb_colors: Vec<&str> = entries
        .iter()
        .filter(|entry| entry["kind"] == json!("rgb"))
        .filter_map(|entry| entry["color"].as_str())
        .collect();
    let mut sorted = rgb_colors.clone();
    sorted.sort();
    assert_eq!(rgb_colors, sorted);
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_get_palette_pages_large_set_and_invalidates_old_continuation() -> TestResult {
    let live = live("NONE").await;
    lua(
        &live,
        r#"
        for index = 1, 60 do
            vim.api.nvim_set_hl(0, string.format("PageColor%03d", index), {
                fg = index * 0x010101,
                bold = index % 2 == 0,
            })
        end
        "#,
    )
    .await;
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut colors_in_order = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0usize;
    let mut first_page_token: Option<String> = None;
    let mut total_entries = 0usize;
    loop {
        let mut arguments = json!({ "connection_id": live.id, "limit": 5 });
        if let Some(token) = &cursor {
            arguments["cursor"] = json!(token);
        }
        let page = call(&live.service, "theme_get_palette", arguments).await?;
        pages += 1;
        assert!(pages < 100, "palette traversal did not terminate");
        let page_total = page["page"]["total"].as_u64().expect("total") as usize;
        if pages == 1 {
            total_entries = page_total;
        } else {
            assert_eq!(
                page_total, total_entries,
                "total must stay stable across pages"
            );
        }
        for entry in array(&page["data"]["palette"]) {
            if entry["kind"] == json!("rgb") {
                colors_in_order.push(entry["color"].as_str().unwrap().to_string());
            }
            if let Some(groups) = entry["direct_groups"].as_array() {
                for group in groups {
                    if let Some(name) = group.as_str().filter(|name| name.starts_with("PageColor"))
                    {
                        *seen.entry(name.to_string()).or_default() += 1;
                    }
                }
            }
        }
        let next = page["page"]["next_cursor"].as_str().map(str::to_string);
        if pages == 1 {
            first_page_token = next.clone();
        }
        cursor = next;
        if cursor.is_none() {
            break;
        }
    }
    assert!(pages > 1, "large palette must paginate");
    for index in 1..=60 {
        let name = format!("PageColor{index:03}");
        assert_eq!(
            seen.get(&name),
            Some(&1),
            "group {name} appears exactly once"
        );
    }
    assert!(
        colors_in_order.windows(2).all(|pair| pair[0] <= pair[1]),
        "pages follow the global color order"
    );

    // Changing definitions invalidates a continuation from an earlier page.
    let first = call(
        &live.service,
        "theme_get_palette",
        json!({ "connection_id": live.id, "limit": 5 }),
    )
    .await?;
    let token = first["page"]["next_cursor"]
        .as_str()
        .expect("first page token")
        .to_string();
    assert_eq!(Some(token.clone()), first_page_token);
    lua(
        &live,
        "vim.api.nvim_set_hl(0, 'PageColor001', { fg = 0x123456 })",
    )
    .await;
    let stale = call(
        &live.service,
        "theme_get_palette",
        json!({ "connection_id": live.id, "limit": 5, "cursor": token }),
    )
    .await
    .expect_err("changed definitions must invalidate the continuation");
    assert_eq!(
        stale.data.as_ref().and_then(|data| data.get("error_type")),
        Some(&json!("continuation_invalidated")),
        "{stale:?}"
    );
    assert_eq!(
        stale.data.as_ref().and_then(|data| data.get("reason")),
        Some(&json!("definitions_changed")),
        "{stale:?}"
    );
    assert_eq!(
        stale
            .data
            .as_ref()
            .and_then(|data| data.get("reread_required")),
        Some(&json!(true)),
        "{stale:?}"
    );

    // Changing query parameters also rejects the old continuation.
    let second = call(
        &live.service,
        "theme_get_palette",
        json!({ "connection_id": live.id, "limit": 5 }),
    )
    .await?;
    let token = second["page"]["next_cursor"]
        .as_str()
        .expect("token")
        .to_string();
    let changed_limit = call(
        &live.service,
        "theme_get_palette",
        json!({ "connection_id": live.id, "limit": 6, "cursor": token }),
    )
    .await
    .expect_err("changed query parameters must invalidate the continuation");
    assert_eq!(
        changed_limit
            .data
            .as_ref()
            .and_then(|data| data.get("reason")),
        Some(&json!("query_parameters_changed")),
        "{changed_limit:?}"
    );
    assert!(total_entries > 60);
    Ok(())
}

// =============================================================================
// Theme region inspection (U3)
// =============================================================================

#[tokio::test]
#[traced_test]
async fn theme_inspect_region_counts_codepoints_and_merges_ranges() -> TestResult {
    let live = live("NONE").await;
    let window_id = lua(
        &live,
        r#"
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { "中文ab", "", "e\u{0301}x" })
        vim.api.nvim_set_hl(0, "RegionRed", { fg = 0xff0000, bg = 0x000000, bold = true })
        vim.api.nvim_set_hl(0, "RegionConflictA", { fg = 0x00ff00 })
        vim.api.nvim_set_hl(0, "RegionConflictB", { fg = 0x0000ff })
        local ns = vim.api.nvim_create_namespace("theme_region_u3")
        vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {
            end_row = 0,
            end_col = 8,
            hl_group = "RegionRed",
            priority = 40,
        })
        local a = vim.api.nvim_create_namespace("theme_region_conflict_a")
        local b = vim.api.nvim_create_namespace("theme_region_conflict_b")
        vim.api.nvim_buf_set_extmark(0, a, 0, 0, {
            end_row = 0,
            end_col = 3,
            hl_group = "RegionConflictA",
            priority = 50,
        })
        vim.api.nvim_buf_set_extmark(0, b, 0, 0, {
            end_row = 0,
            end_col = 3,
            hl_group = "RegionConflictB",
            priority = 50,
        })
        return vim.api.nvim_get_current_win()
        "#,
    )
    .await;
    let window_id = window_id.as_u64().expect("window id");
    let result = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 0 },
            "end": { "row": 2, "col": 4 },
        }),
    )
    .await?;
    let data = &result["data"];
    assert_eq!(data["sample"]["code_points"], json!(7));
    assert_eq!(data["sample"]["scope"], json!("page"));
    assert_eq!(data["complete"], json!(true));
    assert_eq!(data["next_position"], Value::Null);

    let counts = &data["counts"];
    assert_eq!(counts["code_points"], json!(7));
    for role in ["foreground", "background"] {
        let role_counts = &counts[role];
        let known = role_counts["known_total"].as_u64().unwrap();
        let unknown = role_counts["unknown"].as_u64().unwrap();
        let color_sum: u64 = role_counts["colors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["count"].as_u64().unwrap())
            .sum();
        assert_eq!(
            color_sum, known,
            "known_total must equal color sum for {role}"
        );
        assert_eq!(known + unknown, 7, "counts plus unknown for {role}");
        assert_eq!(role_counts["total"], json!(7));
    }
    let fg = &counts["foreground"];
    assert_eq!(fg["unknown"], json!(1), "conflicting 中 is unknown: {fg}");
    let reasons = fg["unknown_reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1);
    assert!(
        reasons[0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("equal priority"),
        "{reasons:?}"
    );
    let red = find(fg["colors"].as_array().unwrap(), |entry| {
        entry["color"] == json!("#FF0000")
    });
    assert_eq!(red["count"], json!(3), "文ab use red foreground: {red}");
    let bg = &counts["background"];
    assert_eq!(bg["unknown"], json!(0));
    let black = find(bg["colors"].as_array().unwrap(), |entry| {
        entry["color"] == json!("#000000")
    });
    assert_eq!(
        black["count"],
        json!(4),
        "line 0 uses RegionRed background: {black}"
    );

    let ranges = data["ranges"].as_array().unwrap();
    assert!(
        ranges.iter().all(|range| range.get("_key").is_none()),
        "internal merge keys must not leak"
    );
    let merged = find(ranges, |range| range["text"] == json!("文ab"));
    assert_eq!(merged["row"], json!(0));
    assert_eq!(merged["start_col"], json!(3));
    assert_eq!(merged["end_col"], json!(8));
    assert_eq!(merged["code_points"], json!(3));
    assert_eq!(merged["foreground"]["color"], json!("#FF0000"));
    assert_eq!(merged["background"]["color"], json!("#000000"));
    let unknown_range = find(ranges, |range| range["text"] == json!("中"));
    assert_eq!(unknown_range["foreground"]["source"], json!("unknown"));
    assert_eq!(unknown_range["foreground"]["color"], Value::Null);
    let candidates = unknown_range["foreground"]["candidates"]
        .as_array()
        .expect("candidates");
    let groups: Vec<&str> = candidates
        .iter()
        .filter_map(|candidate| candidate["group"].as_str())
        .collect();
    assert!(groups.contains(&"RegionConflictA"), "{unknown_range}");
    assert!(groups.contains(&"RegionConflictB"), "{unknown_range}");
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate["priority"] == json!(50)),
        "{unknown_range}"
    );
    let combining = find(ranges, |range| range["row"] == json!(2));
    assert_eq!(combining["code_points"], json!(3));
    assert_eq!(combining["text"], json!("e\u{301}x"));
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_inspect_region_validates_positions_windows_and_empty_ranges() -> TestResult {
    let live = live("NONE").await;
    let windows = lua(
        &live,
        r#"
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { "中文ab", "second" })
        local current = vim.api.nvim_get_current_win()
        vim.cmd("split")
        local extra = vim.api.nvim_get_current_win()
        vim.api.nvim_win_close(extra, true)
        return { current, extra }
        "#,
    )
    .await;
    let window_id = windows[0].as_u64().unwrap();
    let closed_window = windows[1].as_u64().unwrap();

    // Byte column 1 falls inside the 3-byte character 中.
    let middle = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 1 },
            "end": { "row": 0, "col": 8 },
        }),
    )
    .await
    .expect_err("byte inside a character must be rejected");
    assert_eq!(
        middle.data.as_ref().and_then(|data| data.get("error_type")),
        Some(&json!("invalid_position")),
        "{middle:?}"
    );
    assert!(middle.message.contains("inside a character"), "{middle}");

    // Reversed range.
    let reversed = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 1, "col": 0 },
            "end": { "row": 0, "col": 0 },
        }),
    )
    .await
    .expect_err("reversed range must be rejected");
    assert_eq!(
        reversed
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("invalid_range")),
        "{reversed:?}"
    );

    // Closed window.
    let closed = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": closed_window,
            "start": { "row": 0, "col": 0 },
            "end": { "row": 0, "col": 1 },
        }),
    )
    .await
    .expect_err("closed window must be rejected");
    assert_eq!(
        closed.data.as_ref().and_then(|data| data.get("error_type")),
        Some(&json!("invalid_window")),
        "{closed:?}"
    );

    // Empty range returns zero counts with no continuation.
    let empty = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 3 },
            "end": { "row": 0, "col": 3 },
        }),
    )
    .await?;
    assert_eq!(empty["data"]["sample"]["code_points"], json!(0));
    assert_eq!(empty["data"]["counts"]["code_points"], json!(0));
    assert_eq!(
        empty["data"]["counts"]["foreground"]["known_total"],
        json!(0)
    );
    assert_eq!(empty["data"]["counts"]["foreground"]["unknown"], json!(0));
    assert_eq!(empty["data"]["ranges"], json!([]));
    assert_eq!(empty["data"]["complete"], json!(true));
    assert_eq!(empty["page"]["next_cursor"], Value::Null);
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn theme_inspect_region_paginates_and_rejects_changed_state() -> TestResult {
    let live = live("NONE").await;
    let window_id = lua(
        &live,
        r#"
        local line = string.rep("a", 1200)
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { line })
        return vim.api.nvim_get_current_win()
        "#,
    )
    .await
    .as_u64()
    .unwrap();
    let mut cursor: Option<String> = None;
    let mut sampled_total = 0u64;
    let mut pages = 0u64;
    let started = std::time::Instant::now();
    loop {
        let mut arguments = json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 0 },
            "end": { "row": 0, "col": 1200 },
        });
        if let Some(token) = &cursor {
            arguments["cursor"] = json!(token);
        }
        let page = call(&live.service, "theme_inspect_region", arguments).await?;
        pages += 1;
        assert!(pages <= 3, "1200 codepoints must finish in 3 pages of 512");
        let sampled = page["data"]["sample"]["code_points"].as_u64().unwrap();
        assert!(
            sampled <= 512,
            "each page samples at most 512 codepoints: {page}"
        );
        assert_eq!(page["data"]["sample"]["scope"], json!("page"));
        assert_eq!(
            page["data"]["counts"]["foreground"]["known_total"]
                .as_u64()
                .unwrap()
                + page["data"]["counts"]["foreground"]["unknown"]
                    .as_u64()
                    .unwrap(),
            sampled
        );
        sampled_total += sampled;
        if let Some(next) = page["data"]["next_position"]["row"].as_u64() {
            assert!(next <= 1, "next position stays inside the buffer");
        }
        cursor = page["page"]["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            assert_eq!(page["data"]["complete"], json!(true));
            break;
        }
        assert_eq!(page["data"]["complete"], json!(false));
    }
    assert_eq!(pages, 3, "1200 codepoints use three RPC pages");
    assert_eq!(sampled_total, 1200);
    let elapsed = started.elapsed();
    tracing::info!(
        elapsed_ms = elapsed.as_millis(),
        pages,
        "region pagination timing"
    );

    // Editing between pages rejects the continuation.
    let first = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 0 },
            "end": { "row": 0, "col": 1200 },
            "limit": 100,
        }),
    )
    .await?;
    let token = first["page"]["next_cursor"].as_str().unwrap().to_string();
    lua(&live, "vim.api.nvim_buf_set_lines(0, 0, 0, false, { 'x' })").await;
    let edited = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 0 },
            "end": { "row": 0, "col": 1200 },
            "limit": 100,
            "cursor": token,
        }),
    )
    .await
    .expect_err("buffer edit between pages must reject continuation");
    assert_eq!(
        edited.data.as_ref().and_then(|data| data.get("error_type")),
        Some(&json!("continuation_invalidated")),
        "{edited:?}"
    );
    assert_eq!(
        edited.data.as_ref().and_then(|data| data.get("reason")),
        Some(&json!("region_state_changed")),
        "{edited:?}"
    );

    // Switching the window to another buffer rejects the continuation too.
    lua(
        &live,
        r#"
        vim.api.nvim_buf_set_lines(0, 0, -1, false, { string.rep("b", 1200) })
        "#,
    )
    .await;
    let first = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 0 },
            "end": { "row": 0, "col": 1200 },
            "limit": 100,
        }),
    )
    .await?;
    let token = first["page"]["next_cursor"].as_str().unwrap().to_string();
    lua(
        &live,
        &format!(
            "local other = vim.api.nvim_create_buf(false, true); vim.api.nvim_buf_set_lines(other, 0, -1, false, {{ string.rep('c', 1200) }}); vim.api.nvim_win_set_buf({window_id}, other)"
        ),
    )
    .await;
    let switched = call(
        &live.service,
        "theme_inspect_region",
        json!({
            "connection_id": live.id,
            "window_id": window_id,
            "start": { "row": 0, "col": 0 },
            "end": { "row": 0, "col": 1200 },
            "limit": 100,
            "cursor": token,
        }),
    )
    .await
    .expect_err("window buffer switch between pages must reject continuation");
    assert_eq!(
        switched
            .data
            .as_ref()
            .and_then(|data| data.get("error_type")),
        Some(&json!("continuation_invalidated")),
        "{switched:?}"
    );
    Ok(())
}
