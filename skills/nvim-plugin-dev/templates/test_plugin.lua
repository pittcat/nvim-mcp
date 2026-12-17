-- Portable mini.test regression template for commands, mappings, buffer
-- state and lifecycle behavior. Instantiate on demand in the project test
-- directory; do not run the template in place.
local MiniTest = _G.MiniTest or require('mini.test')

local child = MiniTest.new_child_neovim()

local function init_path()
  return vim.env.NVIM_PLUGIN_TEST_INIT
    or vim.fn.fnamemodify('tests/minimal_init.lua', ':p')
end

--- Start a fresh child Neovim and load the project minimal init.
local function setup()
  if child.is_running() then
    child.restart()
  else
    child.start()
  end
  child.cmd('source ' .. vim.fn.fnameescape(init_path()))
end

local function teardown()
  if child.is_running() then
    child.stop()
  end
end

--- Fail unless `module_name` was loaded from inside the project root.
-- Prevents a test from passing against a host-installed fixed copy.
local function expect_project_module(module_name)
  local module = require(module_name)
  local callable = nil
  if type(module) == 'function' then
    callable = module
  elseif type(module) == 'table' then
    for _, value in pairs(module) do
      if type(value) == 'function' then
        callable = value
        break
      end
    end
  end
  MiniTest.expect.equality(
    type(callable),
    'function',
    { fail_reason = 'module ' .. module_name .. ' exposes no callable' }
  )
  local info = debug.getinfo(callable, 'S')
  local source = vim.fn.fnamemodify((info.source or ''):gsub('^@', ''), ':p')
  local root = vim.fn.fnamemodify(
    vim.env.NVIM_PLUGIN_EXPECTED_ROOT
      or vim.env.NVIM_PLUGIN_ROOT
      or vim.fn.getcwd(),
    ':p'
  )
  MiniTest.expect.equality(
    source:sub(1, #root),
    root,
    { fail_reason = 'module ' .. module_name .. ' loaded from ' .. source }
  )
end

local T = MiniTest.new_set({
  hooks = {
    post_case = teardown,
  },
})

T['project regression'] = function()
  setup()
  -- @PROJECT_TEST_BODY@
  error('replace @PROJECT_TEST_BODY@ before running this template')
end

return T
