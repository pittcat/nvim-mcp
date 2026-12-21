-- Standalone offline regression runner template. Copy to tests/run_regression.lua.
-- Generated tests replace the defaults below or pass them with environment
-- variables; no MCP server, agent or network access is required.
--
--   NVIM_PLUGIN_DEPS="/path/to/mini.nvim" \
--     nvim --headless -u NONE -i NONE -n -l tests/run_regression.lua
local DEFAULT_TEST_FILE = '@TEST_FILE@'
local DEFAULT_CASE_ID = '@CASE_ID@'
local DEFAULT_ASSERTION_ID = '@ASSERTION_ID@'
local DEFAULT_PLUGIN_MODULE = '@PLUGIN_MODULE@'

local root = vim.fn.fnamemodify((vim.env.NVIM_PLUGIN_ROOT or vim.fn.getcwd()), ':p'):gsub('/$', '')
local test_file = vim.env.NVIM_MCP_TEST_FILE or DEFAULT_TEST_FILE
local case_id = vim.env.NVIM_MCP_CASE_ID or DEFAULT_CASE_ID
local assertion_id = vim.env.NVIM_MCP_ASSERTION_ID or DEFAULT_ASSERTION_ID
local plugin_module = vim.env.NVIM_MCP_PLUGIN_MODULE or DEFAULT_PLUGIN_MODULE
local result_path = vim.env.NVIM_MCP_RESULT_PATH or 'tests/regression_result.json'

local report = {
  status = 'blocked',
  reason = 'not_finished',
  test_file = test_file,
  case_id = case_id,
  assertion_id = assertion_id,
  cases = {},
  cleanup = { ran = false, child_closed = false },
}

local function finish(code, status, reason)
  report.status = status
  report.reason = reason
  local dir = vim.fn.fnamemodify(result_path, ':h')
  if dir ~= '' and dir ~= '.' then vim.fn.mkdir(dir, 'p') end
  local file = io.open(result_path, 'w')
  if file then file:write(vim.json.encode(report)); file:close() end
  io.stdout:write(status .. ': ' .. reason .. '\n')
  os.exit(code)
end

local init = root .. '/tests/minimal_init.lua'
if vim.fn.filereadable(init) == 1 then
  dofile(init)
else
  vim.opt.runtimepath:prepend(root)
  for _, dep in ipairs(vim.split(vim.env.NVIM_PLUGIN_DEPS or '', ',', { trimempty = true })) do
    vim.opt.runtimepath:append(vim.fn.fnamemodify(dep, ':p'))
  end
end

local ok_mini, MiniTest = pcall(require, 'mini.test')
if not ok_mini then
  report.detail = 'mini.test is unavailable; pass NVIM_PLUGIN_DEPS'
  finish(3, 'blocked', 'missing_dependency')
end

local abs_test = vim.fn.fnamemodify(test_file, ':p')
local source_text = vim.fn.filereadable(abs_test) == 1
  and table.concat(vim.fn.readfile(abs_test), '\n') or nil
if not source_text then
  report.detail = 'test file not found: ' .. abs_test
  finish(4, 'blocked', 'invalid_test_file')
end
local chunk, load_err = loadfile(abs_test)
if not chunk then
  report.detail = tostring(load_err)
  finish(4, 'blocked', 'invalid_test_syntax')
end
if source_text:find('assert%s*%(%s*true%s*%)')
  or source_text:find('equality%s*%(%s*true%s*,%s*true%s*%)') then
  report.detail = 'tautological assertion detected'
  finish(4, 'blocked', 'invalid_assertion')
end

if plugin_module ~= '' and plugin_module ~= '@PLUGIN_MODULE@' then
  local canon_root = vim.fn.fnamemodify(root, ':p')
  local module_path = plugin_module:gsub('%.', '/')
  local source = nil
  for _, rel in ipairs({ 'lua/' .. module_path .. '/init.lua', 'lua/' .. module_path .. '.lua' }) do
    local files = vim.api.nvim_get_runtime_file(rel, true)
    for _, file in ipairs(files) do
      local canon = vim.fn.fnamemodify(file, ':p')
      if canon:sub(1, #canon_root) == canon_root then source = canon break end
      source = source or canon
    end
    if source then break end
  end
  if not source then
    report.detail = 'plugin module not found: ' .. plugin_module
    finish(3, 'blocked', 'missing_dependency')
  end
  if source:sub(1, #canon_root) ~= canon_root then
    report.detail = source
    finish(3, 'blocked', 'plugin_outside_project')
  end
  report.plugin_source = source
end

local ok_collect, cases = pcall(MiniTest.collect, {
  find_files = function() return { abs_test } end,
})
if not ok_collect or #cases == 0 then
  report.detail = tostring(cases)
  finish(4, 'blocked', 'zero_tests')
end

local done = false
local function finish_run()
  local failed_expected = false
  local other_failures = {}
  local failed_cases = 0
  for _, case in ipairs(cases) do
    local fails = (case.exec and case.exec.fails) or {}
    local notes = (case.exec and case.exec.notes) or {}
    table.insert(report.cases, {
      desc = table.concat(case.desc or {}, ' / '),
      state = (case.exec and case.exec.state) or 'Not run',
      fails = fails,
      notes = notes,
    })
    if #fails > 0 then failed_cases = failed_cases + 1 end
    for _, fail in ipairs(fails) do
      local text = tostring(fail)
      local payload = text:match('NVIM_MCP_ASSERT_FAIL (%b{})')
      local matched = false
      if payload then
        local ok, decoded = pcall(vim.json.decode, payload)
        if ok and type(decoded) == 'table' and decoded.assertion_id == assertion_id then
          matched = true
          failed_expected = true
          report.expected = decoded.expected
          report.actual = decoded.actual
          report.signals = decoded.signals or {}
        end
      end
      if not matched then table.insert(other_failures, text) end
    end
  end
  report.cases_executed = #cases
  report.cases_failed = failed_cases
  report.cleanup = { ran = true, child_closed = true }
  if failed_expected and #other_failures == 0 then
    done = true
    finish(1, 'failed', 'expected_assertion_failed')
  elseif #other_failures > 0 or failed_cases > 0 then
    report.other_failures = other_failures
    done = true
    finish(1, 'failed', 'other_failure')
  else
    done = true
    finish(0, 'passed', 'all_passed')
  end
end

MiniTest.execute(cases, {
  reporter = { start = function() end, update = function() end, finish = finish_run },
})
local deadline = vim.uv.now() + 60000
while not done and vim.uv.now() < deadline do vim.wait(10) end
finish(3, 'blocked', 'runner_timeout')
