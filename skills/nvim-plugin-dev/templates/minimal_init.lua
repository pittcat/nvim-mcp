-- Standalone headless Neovim entry for a plugin project's mini.test suite.
--
-- Copy this file into the project (for example `tests/minimal_init.lua`) and
-- run from the project root:
--
--   nvim --headless -n -i NONE -u tests/minimal_init.lua \
--     -c "lua require('mini.test').run()"
--
-- No MCP server, agent or network access is required. Offline dependencies
-- are passed as a comma-separated list of local plugin directories:
--   NVIM_PLUGIN_DEPS="/path/to/mini.nvim,/path/to/other-plugin"
-- Optional overrides: NVIM_PLUGIN_ROOT (defaults to cwd) and
-- NVIM_PLUGIN_BOOTSTRAP (a Lua file evaluated after the options).
local root = vim.fn.fnamemodify(vim.env.NVIM_PLUGIN_ROOT or vim.fn.getcwd(), ':p')
vim.opt.runtimepath:prepend(root)

for _, dep in ipairs(vim.split(vim.env.NVIM_PLUGIN_DEPS or '', ',', { trimempty = true })) do
  vim.opt.runtimepath:append(vim.fn.fnamemodify(dep, ':p'))
end
vim.opt.runtimepath:append(vim.fn.getcwd())

vim.opt.swapfile = false
vim.opt.shadafile = 'NONE'
vim.opt.backup = false
vim.opt.writebackup = false
vim.opt.termguicolors = true
vim.opt.signcolumn = 'yes'

-- Setup mini.test when it is available in the declared dependencies.
local ok, mini_test = pcall(require, 'mini.test')
if ok then
  mini_test.setup({ silent = true })
end

-- When this file is sourced in an already running Neovim (for example from a
-- mini.test child), load the project's plugin scripts explicitly. During
-- startup (`-u`) Neovim loads them after this file automatically.
if vim.v.vim_did_enter == 1 then
  for _, pattern in ipairs({ 'plugin/**/*.lua', 'plugin/**/*.vim' }) do
    for _, file in ipairs(vim.fn.globpath(root, pattern, false, true)) do
      if file:match('%.lua$') then
        dofile(file)
      else
        vim.cmd('source ' .. vim.fn.fnameescape(file))
      end
    end
  end
end

if vim.env.NVIM_PLUGIN_BOOTSTRAP and vim.env.NVIM_PLUGIN_BOOTSTRAP ~= '' then
  dofile(vim.env.NVIM_PLUGIN_BOOTSTRAP)
end
