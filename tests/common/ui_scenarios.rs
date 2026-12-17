//! Shared offline Neovim fixture and scenario matrix helpers (Verification
//! Contract). The fixture drives real Neovim keymaps and buffers; assertions
//! read only from the selected backend's frames.

use super::McpSession;
use serde_json::{Value, json};

pub const SCENARIOS: [&str; 6] = [
    "file_search",
    "file_tree",
    "completion_menu",
    "float",
    "statusline",
    "async_loading",
];

pub fn fixture_lua() -> &'static str {
    r#"
local api = vim.api
_G.Fixture = {}
local function scratch()
  vim.cmd('enew!')
  vim.bo.buftype = 'nofile'
  vim.bo.bufhidden = 'wipe'
  vim.bo.swapfile = false
  vim.o.number = false
  vim.o.wrap = false
  vim.o.laststatus = 2
  return api.nvim_get_current_buf()
end
local cwd = vim.fn.getcwd()
vim.fn.writefile({'return "ALPHA-FILE"'}, cwd .. '/alpha.lua')
vim.fn.writefile({'return "BETA-FILE"'}, cwd .. '/beta.lua')

-- File search: real insert-mode typing filters the result list.
vim.keymap.set('n', '<F2>', function()
  local buf = scratch()
  api.nvim_buf_set_lines(buf, 0, -1, false, {'Search: ', 'Results:', '  alpha.lua', '  beta.lua'})
  api.nvim_create_autocmd({'TextChangedI', 'TextChanged'}, {buffer = buf, callback = function()
    local q = api.nvim_buf_get_lines(buf, 0, 1, false)[1] or ''
    q = q:gsub('^Search:%s*', '')
    local res = {}
    for _, name in ipairs({'alpha.lua', 'beta.lua'}) do
      if q == '' or name:find(q, 1, true) then
        table.insert(res, '  ' .. name)
      end
    end
    api.nvim_buf_set_lines(buf, 2, -1, false, res)
  end})
  vim.keymap.set('n', '<CR>', function()
    local line = api.nvim_get_current_line():gsub('^%s+', '')
    if line == 'alpha.lua' or line == 'beta.lua' then
      vim.cmd('edit ' .. vim.fn.fnameescape(cwd .. '/' .. line))
    end
  end, {buffer = buf})
  vim.cmd('startinsert!')
end)

-- File tree: two expandable levels with same-named files at different depths.
_G.Fixture.tree_src = false
_G.Fixture.tree_nested = false
function _G.Fixture.render_tree()
  local buf = api.nvim_get_current_buf()
  local lines = {'tree/'}
  table.insert(lines, '  ' .. (_G.Fixture.tree_src and '[-]' or '[+]') .. ' src/')
  if _G.Fixture.tree_src then
    table.insert(lines, '    alpha.lua')
  end
  table.insert(lines, '  ' .. (_G.Fixture.tree_nested and '[-]' or '[+]') .. ' nested/')
  if _G.Fixture.tree_nested then
    table.insert(lines, '    inner/')
    table.insert(lines, '      alpha.lua')
  end
  api.nvim_buf_set_lines(buf, 0, -1, false, lines)
end
vim.keymap.set('n', '<F5>', function()
  _G.Fixture.tree_src = not _G.Fixture.tree_src
  _G.Fixture.render_tree()
end)
vim.keymap.set('n', '<F6>', function()
  _G.Fixture.tree_nested = not _G.Fixture.tree_nested
  _G.Fixture.render_tree()
end)
vim.keymap.set('n', '<F7>', function()
  _G.Fixture.tree_src = false
  _G.Fixture.tree_nested = false
  _G.Fixture.render_tree()
end)

-- Completion: omnifunc candidates in a fresh insert buffer.
vim.keymap.set('n', '<F9>', function()
  local buf = scratch()
  api.nvim_buf_set_lines(buf, 0, -1, false, {''})
  _G.FixtureComplete = function(findstart, base)
    if findstart == 1 then
      return 0
    end
    local res = {}
    for _, item in ipairs({'alpha', 'beta'}) do
      if item:sub(1, #base) == base then
        table.insert(res, item)
      end
    end
    return res
  end
  vim.bo[buf].omnifunc = 'v:lua.FixtureComplete'
  api.nvim_win_set_cursor(0, {1, 0})
end)

-- Floating window over a body that contains the same title text.
_G.Fixture.float_win = nil
vim.keymap.set('n', '<F4>', function()
  local buf = scratch()
  api.nvim_buf_set_lines(buf, 0, -1, false, {'Body header', 'PopupTitle body', 'Body tail'})
  local fbuf = api.nvim_create_buf(false, true)
  api.nvim_buf_set_lines(fbuf, 0, -1, false, {'PopupTitle', 'FLOAT-CONTENT'})
  _G.Fixture.float_win = api.nvim_open_win(fbuf, true, {
    relative = 'editor',
    anchor = 'NW',
    row = 2,
    col = 4,
    width = 20,
    height = 2,
    border = 'single',
    title = 'PopupTitle',
  })
end)
vim.keymap.set('n', '<F3>', function()
  if _G.Fixture.float_win and api.nvim_win_is_valid(_G.Fixture.float_win) then
    api.nvim_win_close(_G.Fixture.float_win, true)
  end
  _G.Fixture.float_win = nil
end)

-- Statusline branch marker on the right side; body carries the same name.
_G.Fixture.branch = 'BRANCH-MAIN'
_G.FixtureStatus = function()
  return _G.Fixture.branch
end
vim.keymap.set('n', '<F1>', function()
  local buf = scratch()
  api.nvim_buf_set_lines(buf, 0, -1, false, {'Body BRANCH-MAIN', 'line2', 'line3'})
  vim.o.statusline = '%f%=%{v:lua.FixtureStatus()}'
  vim.o.laststatus = 2
end)
vim.keymap.set('n', '<F8>', function()
  _G.Fixture.branch = 'BRANCH-FEAT'
  vim.o.statusline = '%f%=%{v:lua.FixtureStatus()}'
  vim.cmd('redrawstatus')
end)

-- Async loading with a brief pause between chunks.
vim.keymap.set('n', ',l', function()
  local buf = scratch()
  api.nvim_buf_set_lines(buf, 0, -1, false, {'Loading...'})
  vim.defer_fn(function()
    if api.nvim_buf_is_valid(buf) then
      api.nvim_buf_set_lines(buf, 0, -1, false, {'加载中 3'})
    end
  end, 120)
  vim.defer_fn(function()
    if api.nvim_buf_is_valid(buf) then
      api.nvim_buf_set_lines(buf, 0, -1, false, {'完成 12 条结果'})
    end
  end, 260)
end)
vim.keymap.set('n', ',k', function()
  local buf = scratch()
  api.nvim_buf_set_lines(buf, 0, -1, false, {'Loading...'})
end)
vim.keymap.set('n', ',e', function()
  local buf = scratch()
  api.nvim_buf_set_lines(buf, 0, -1, false, {'Loading...'})
  vim.defer_fn(function()
    if api.nvim_buf_is_valid(buf) then
      api.nvim_buf_set_lines(buf, 0, -1, false, {'完成 12 条结果'})
    end
  end, 120)
end)
return true
"#
}

pub fn setup_step() -> Value {
    json!({"type": "lua", "code": fixture_lua()})
}

pub async fn create_fixture(
    session: &mut McpSession,
    backend: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let created = session
        .call(
            "debug_sandbox",
            json!({
                "action": "create",
                "mode": "clean",
                "ui_backend": backend,
                "cols": 80,
                "rows": 24
            }),
        )
        .await?;
    Ok(created["data"]["experiment_id"]
        .as_str()
        .unwrap()
        .to_string())
}

pub async fn destroy_fixture(session: &mut McpSession, id: &str) {
    let _ = session
        .call(
            "debug_sandbox",
            json!({"action": "destroy", "experiment_id": id}),
        )
        .await;
}

pub async fn run_steps(
    session: &mut McpSession,
    id: &str,
    steps: Value,
    timeout_ms: u64,
) -> Result<Value, Box<dyn std::error::Error>> {
    session
        .call(
            "debug_sandbox",
            json!({
                "action": "run",
                "experiment_id": id,
                "steps": steps,
                "timeout_ms": timeout_ms
            }),
        )
        .await
}

pub fn assert_pass(report: &Value, label: &str) -> Result<(), Box<dyn std::error::Error>> {
    if report["data"]["verdict"] != json!("pass") {
        return Err(format!("{label} did not pass: {report}").into());
    }
    Ok(())
}

pub fn assert_failed(report: &Value, label: &str) -> Result<(), Box<dyn std::error::Error>> {
    if report["data"]["verdict"] == json!("pass") {
        return Err(format!("{label} unexpectedly passed: {report}").into());
    }
    Ok(())
}

pub async fn scenario_file_search(
    session: &mut McpSession,
    id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let report = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": "<F2>"},
            {"type": "keys", "keys": "bet<Esc>"},
            {"type": "screen_wait", "condition": "text_absent", "text": "  alpha.lua", "timeout_ms": 2000},
            {"type": "screen_wait", "condition": "text_present", "text": "  beta.lua", "timeout_ms": 2000},
            {"type": "keys", "keys": "2j"},
            {"type": "keys", "keys": "<CR>"},
            {"type": "screen_wait", "condition": "text_present", "text": "BETA-FILE", "timeout_ms": 2000},
            {"type": "screen_assert", "frame_id": "step:7", "text": "BETA-FILE"}
        ]),
        3000,
    )
    .await?;
    assert_pass(&report, "file_search")?;

    // Counterexample: keyword present but the result area is empty; the
    // region-scoped assertion must fail.
    let counter = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": "<F2>"},
            {"type": "keys", "keys": "zzz<Esc>"},
            {"type": "screen_wait", "condition": "text_absent", "text": "beta.lua", "timeout_ms": 2000},
            {"type": "screen"},
            {"type": "screen_assert", "frame_id": "step:4", "region": {"row": 2, "col": 0, "width": 30, "height": 2}, "pattern": "beta\\.lua"}
        ]),
        3000,
    )
    .await?;
    assert_failed(&counter, "file_search counterexample")?;
    Ok(())
}

pub async fn scenario_file_tree(
    session: &mut McpSession,
    id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let report = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": "<F5>"},
            {"type": "keys", "keys": "<F6>"},
            {"type": "screen_wait", "condition": "text_present", "text": "      alpha.lua", "timeout_ms": 2000},
            {"type": "screen"},
            {"type": "screen_assert", "frame_id": "step:4", "line": 5, "col": 6, "text_at": "alpha.lua"},
            {"type": "screen_assert", "frame_id": "step:4", "line": 2, "col": 4, "text_at": "alpha.lua"},
            {"type": "keys", "keys": "<F7>"},
            {"type": "screen_wait", "condition": "text_absent", "text": "      alpha.lua", "timeout_ms": 2000},
            {"type": "keys", "keys": "<F5>"},
            {"type": "keys", "keys": "<F6>"},
            {"type": "screen_wait", "condition": "text_present", "text": "      alpha.lua", "timeout_ms": 2000}
        ]),
        3000,
    )
    .await?;
    assert_pass(&report, "file_tree")?;

    // Counterexample: same-named file exists at another level; asserting the
    // wrong indent column must fail.
    let counter = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": "<F5>"},
            {"type": "keys", "keys": "<F6>"},
            {"type": "screen"},
            {"type": "screen_assert", "frame_id": "step:3", "line": 5, "col": 4, "text_at": "alpha.lua"}
        ]),
        3000,
    )
    .await?;
    assert_failed(&counter, "file_tree counterexample")?;
    Ok(())
}

pub async fn scenario_completion_menu(
    session: &mut McpSession,
    id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let report = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": "<F9>"},
            {"type": "keys", "keys": "A<C-x><C-o>"},
            {"type": "screen_wait", "condition": "text_present", "text": "alpha", "timeout_ms": 2000},
            {"type": "keys", "keys": "<C-n>"},
            {"type": "screen_wait", "condition": "text_present", "text": "beta", "timeout_ms": 2000},
            {"type": "keys", "keys": "<C-y><Esc>"},
            {"type": "screen_wait", "condition": "text_absent", "text": "Omni completion", "timeout_ms": 2000},
            {"type": "screen", "frame_id": "step:7"},
            {"type": "screen_assert", "frame_id": "step:7", "line": 0, "col": 0, "text_at": "beta"}
        ]),
        3000,
    )
    .await?;
    assert_pass(&report, "completion_menu")?;

    // Counterexample: cancelling completion leaves the original text, so the
    // committed-text assertion fails.
    let counter = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": "<F9>"},
            {"type": "keys", "keys": "A<C-x><C-o>"},
            {"type": "screen_wait", "condition": "text_present", "text": "alpha", "timeout_ms": 2000},
            {"type": "keys", "keys": "<C-e><Esc>"},
            {"type": "screen_wait", "condition": "text_absent", "text": "Omni completion", "timeout_ms": 2000},
            {"type": "screen_assert", "text": "beta"}
        ]),
        3000,
    )
    .await?;
    assert_failed(&counter, "completion_menu counterexample")?;
    Ok(())
}

pub async fn scenario_float(
    session: &mut McpSession,
    id: &str,
    backend: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if backend == "persistent" {
        let report = run_steps(
            session,
            id,
            json!([
                setup_step(),
                {"type": "keys", "keys": "<F4>"},
                {"type": "screen_wait", "condition": "text_present", "text": "FLOAT-CONTENT", "timeout_ms": 2000},
                {"type": "screen_assert", "float_path": "floats.0", "path": "width", "op": "eq", "value": 20},
                {"type": "screen_assert", "float_path": "floats.0", "condition": "visible"},
                {"type": "resize", "width": 100, "height": 32},
                {"type": "screen_assert", "float_path": "floats.0", "condition": "visible"},
                {"type": "keys", "keys": "<F3>"},
                {"type": "screen_wait", "condition": "text_absent", "text": "FLOAT-CONTENT", "timeout_ms": 2000},
                {"type": "screen_assert", "path": "count", "op": "eq", "value": 0},
                {"type": "screen_assert", "region": {"row": 0, "col": 0, "width": 20, "height": 1}, "text": "Body header"}
            ]),
            3000,
        )
        .await?;
        assert_pass(&report, "float persistent")?;
        // Counterexample: body has the same title text, but asserting the
        // wrong region for the float content must fail.
        let counter = run_steps(
            session,
            id,
            json!([
                setup_step(),
                {"type": "keys", "keys": "<F4>"},
                {"type": "screen_wait", "condition": "text_present", "text": "FLOAT-CONTENT", "timeout_ms": 2000},
                {"type": "screen_assert", "region": {"row": 1, "col": 0, "width": 20, "height": 1}, "text": "FLOAT-CONTENT"}
            ]),
            3000,
        )
        .await?;
        assert_failed(&counter, "float persistent counterexample")?;
    } else {
        let report = run_steps(
            session,
            id,
            json!([
                setup_step(),
                {"type": "keys", "keys": "<F4>"},
                {"type": "screen_wait", "condition": "text_present", "text": "FLOAT-CONTENT", "timeout_ms": 2000},
                {"type": "screen_assert", "frame_id": "step:2", "text": "PopupTitle"},
                {"type": "resize", "width": 100, "height": 32},
                {"type": "screen_wait", "condition": "text_present", "text": "FLOAT-CONTENT", "timeout_ms": 2000},
                {"type": "keys", "keys": "<F3>"},
                {"type": "screen_wait", "condition": "text_absent", "text": "FLOAT-CONTENT", "timeout_ms": 2000},
                {"type": "screen_assert", "text": "Body header"}
            ]),
            3000,
        )
        .await?;
        assert_pass(&report, "float terminal")?;
        // Counterexample: the same text appears in the float, not in the
        // asserted body region.
        let counter = run_steps(
            session,
            id,
            json!([
                setup_step(),
                {"type": "keys", "keys": "<F4>"},
                {"type": "screen_wait", "condition": "text_present", "text": "FLOAT-CONTENT", "timeout_ms": 2000},
                {"type": "screen_assert", "region": {"row": 0, "col": 0, "width": 20, "height": 1}, "text": "FLOAT-CONTENT"}
            ]),
            3000,
        )
        .await?;
        assert_failed(&counter, "float terminal counterexample")?;
    }
    Ok(())
}

pub async fn scenario_statusline(
    session: &mut McpSession,
    id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let report = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": "<F1>"},
            {"type": "screen"},
            {"type": "keys", "keys": "<F8>"},
            {"type": "screen_wait", "condition": "changed", "since": "step:2", "timeout_ms": 2000},
            {"type": "resize", "width": 100, "height": 32},
            {"type": "screen_wait", "condition": "text_present", "text": "BRANCH-FEAT", "timeout_ms": 2000},
            {"type": "screen_diff", "base": "step:2", "target": "step:4"}
        ]),
        3000,
    )
    .await?;
    assert_pass(&report, "statusline")?;
    let steps = report["data"]["run"]["steps"].as_array().unwrap();
    let diff = &steps[7]["result"];
    let diff_text = diff.to_string();
    assert!(
        diff_text.contains("BRANCH-FEAT"),
        "statusline diff missing branch change: {diff}"
    );
    let frame = &steps[6]["result"]["matched_frame"];
    let frame_id = frame["frame_id"].as_str().unwrap().to_string();
    let width = frame["width"].as_u64().unwrap() as usize;
    let lines = frame["lines"].as_array().unwrap();
    let row = lines
        .iter()
        .position(|line| line.as_str().unwrap_or("").contains("BRANCH-FEAT"))
        .expect("statusline frame contains branch marker");
    assert!(
        row >= lines.len().saturating_sub(4),
        "branch marker was not on the bottom statusline row: row {row} of {}",
        lines.len()
    );
    let line = lines[row].as_str().unwrap();
    let col = line.find("BRANCH-FEAT").unwrap_or(0);
    assert!(
        col >= width / 2,
        "statusline marker not on the right side: col {col}, width {width}"
    );

    let assert_report = run_steps(
        session,
        id,
        json!([
            {"type": "screen_assert", "frame_id": frame_id, "region": {"row": row, "col": col, "width": 11, "height": 1}, "pattern": "BRANCH-FEAT"}
        ]),
        3000,
    )
    .await?;
    assert_pass(&assert_report, "statusline region assertion")?;

    // Counterexamples: body contains the same branch text, while the old
    // statusline value no longer matches the statusline row.
    let wrong_row = run_steps(
        session,
        id,
        json!([
            {"type": "screen_assert", "frame_id": frame_id, "region": {"row": 0, "col": 0, "width": 30, "height": 1}, "pattern": "BRANCH-FEAT"}
        ]),
        3000,
    )
    .await?;
    assert_failed(&wrong_row, "statusline wrong body region")?;
    let stale = run_steps(
        session,
        id,
        json!([
            {"type": "screen_assert", "frame_id": frame_id, "region": {"row": row, "col": col, "width": 11, "height": 1}, "pattern": "BRANCH-MAIN"}
        ]),
        3000,
    )
    .await?;
    assert_failed(&stale, "statusline stale value")?;
    Ok(())
}

pub async fn scenario_async_loading(
    session: &mut McpSession,
    id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let report = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": ",l"},
            {"type": "screen_wait", "condition": "text_present", "text": "Loading...", "timeout_ms": 1000},
            {"type": "screen_wait", "condition": "text_present", "pattern": "完成 \\d+ 条结果", "timeout_ms": 3000},
            {"type": "screen_assert", "frame_id": "step:3", "region": {"row": 0, "col": 0, "width": 40, "height": 1}, "text": "完成 12 条结果"},
            {"type": "screen_wait", "condition": "text_absent", "text": "Loading...", "timeout_ms": 200}
        ]),
        3000,
    )
    .await?;
    assert_pass(&report, "async_loading")?;

    // Counterexample: stuck at Loading times out with same-frame evidence.
    let stuck = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": ",k"},
            {"type": "screen_wait", "condition": "text_present", "text": "Loading...", "timeout_ms": 1000},
            {"type": "screen_wait", "condition": "text_present", "pattern": "完成 \\d+ 条结果", "timeout_ms": 150}
        ]),
        2000,
    )
    .await?;
    assert_failed(&stuck, "async stuck")?;
    let step = &stuck["data"]["run"]["steps"][3];
    assert_eq!(step["status"], json!("timeout"));
    assert_eq!(step["result"]["has_evidence"], json!(true));
    assert!(
        step["result"]["excerpt"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("Loading...")
    );

    // Early silence: the brief pause does not satisfy a 200 ms idle window
    // until the final refresh resets the clock.
    let early = run_steps(
        session,
        id,
        json!([
            setup_step(),
            {"type": "keys", "keys": ",e"},
            {"type": "screen_wait", "condition": "idle", "idle_ms": 200, "timeout_ms": 1500}
        ]),
        2500,
    )
    .await?;
    assert_pass(&early, "async early silence")?;
    let wait = &early["data"]["run"]["steps"][2]["result"];
    assert!(
        wait["elapsed_ms"].as_u64().unwrap_or(0) >= 250,
        "idle matched before the final refresh's quiet window: {wait}"
    );
    let matched_id = wait["frame_id"].as_str().unwrap().to_string();
    let check = run_steps(
        session,
        id,
        json!([
            {"type": "screen_assert", "frame_id": matched_id, "text": "完成 12 条结果"}
        ]),
        2000,
    )
    .await?;
    assert_pass(&check, "async early silence frame")?;
    Ok(())
}

pub async fn run_scenario_on(
    session: &mut McpSession,
    id: &str,
    backend: &str,
    scenario: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    match scenario {
        "file_search" => scenario_file_search(session, id).await,
        "file_tree" => scenario_file_tree(session, id).await,
        "completion_menu" => scenario_completion_menu(session, id).await,
        "float" => scenario_float(session, id, backend).await,
        "statusline" => scenario_statusline(session, id).await,
        "async_loading" => scenario_async_loading(session, id).await,
        other => Err(format!("unknown scenario {other}").into()),
    }
}

pub async fn run_scenario(
    session: &mut McpSession,
    backend: &str,
    scenario: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let id = create_fixture(session, backend).await?;
    let outcome = run_scenario_on(session, &id, backend, scenario).await;
    destroy_fixture(session, &id).await;
    outcome
}
