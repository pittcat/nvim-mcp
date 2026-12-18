-- Trusted live-debug replay regression fixture (U9).
-- Tests replace BEHAVIOR with "bad" or "reverted" to simulate the old plugin
-- behavior; the fixed version keeps the transient window visible.
local BEHAVIOR = "fixed" -- regression-behavior

local function configured_width()
    if type(vim.g) == "table" and vim.g.regression_width ~= nil then
        return tonumber(vim.g.regression_width) or 0
    end
    return 0
end

local function open_regression()
    local width = configured_width()
    if width <= 0 and BEHAVIOR ~= "fixed" then
        -- Old behavior: a zero-width request opens a transient float that
        -- disappears almost immediately, leaving no visible marker.
        local buf = vim.api.nvim_create_buf(false, true)
        vim.api.nvim_buf_set_lines(buf, 0, -1, false, { "REGRESSION:visible" })
        local win = vim.api.nvim_open_win(buf, false, {
            relative = "editor",
            anchor = "NW",
            row = 1,
            col = 1,
            width = 12,
            height = 1,
            border = "single",
            style = "minimal",
        })
        vim.defer_fn(function()
            if vim.api.nvim_win_is_valid(win) then
                vim.api.nvim_win_close(win, true)
            end
            pcall(vim.api.nvim_buf_delete, buf, { force = true })
        end, 20)
        return
    end
    local actual_width = 18
    if width > 0 then
        actual_width = width
    end
    local buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, { "REGRESSION:visible" })
    _G.REGRESSION_WIN = vim.api.nvim_open_win(buf, false, {
        relative = "editor",
        anchor = "NW",
        row = 1,
        col = 1,
        width = actual_width,
        height = 1,
        border = "single",
        style = "minimal",
    })
end

vim.keymap.set("n", "<C-x>", open_regression, { noremap = true })
