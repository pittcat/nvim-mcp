-- Portable mini.test UI regression template. Instantiate on demand in the
-- project's test directory; do not run the template in place.
--
-- The child has an explicit size and fixed inputs. Assert state/geometry/text
-- first; use reference screenshots only when state cannot express the
-- behavior. Never refresh an approved baseline automatically.
local MiniTest = _G.MiniTest or require('mini.test')

local child = MiniTest.new_child_neovim()

local function init_path()
  return vim.env.NVIM_PLUGIN_TEST_INIT
    or vim.fn.fnamemodify('tests/minimal_init.lua', ':p')
end

local function setup(width, height)
  if child.is_running() then
    child.restart()
  else
    child.start()
  end
  child.cmd('set lines=' .. tostring(height or 24) .. ' columns=' .. tostring(width or 80))
  child.cmd('source ' .. vim.fn.fnameescape(init_path()))
end

local function teardown()
  if child.is_running() then
    child.stop()
  end
end

--- Wait for a condition with a deadline and report the actual state.
local function wait_until(condition, timeout_ms, describe)
  local ok = vim.wait(timeout_ms or 2000, condition, 10)
  MiniTest.expect.equality(
    ok,
    true,
    { fail_reason = 'timed out waiting' .. (describe and (': ' .. describe()) or '') }
  )
end

--- Visible floating windows with their config and content lines.
local function floating_windows()
  local out = {}
  for _, win in ipairs(child.api.nvim_list_wins()) do
    local cfg = child.api.nvim_win_get_config(win)
    if cfg.relative ~= '' then
      local buf = child.api.nvim_win_get_buf(win)
      table.insert(out, {
        win = win,
        config = cfg,
        lines = child.api.nvim_buf_get_lines(buf, 0, -1, false),
      })
    end
  end
  return out
end

local T = MiniTest.new_set({
  hooks = {
    post_case = teardown,
  },
})

T['ui regression'] = function()
  setup(80, 24)
  -- @PROJECT_TEST_BODY@
  error('replace @PROJECT_TEST_BODY@ before running this template')
end

return T
