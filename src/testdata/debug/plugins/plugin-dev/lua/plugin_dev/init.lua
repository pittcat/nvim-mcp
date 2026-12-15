-- Plugin development fixture: a module whose implementation can be edited
-- and reloaded during tests.
local M = {}

M.version = "v1"

function M.setup(opts)
    vim.g.plugin_dev_setup_count = (vim.g.plugin_dev_setup_count or 0) + 1
    vim.g.plugin_dev_setup_value = opts and opts.value or "none"
    return M
end

function M.answer()
    return 42
end

return M
