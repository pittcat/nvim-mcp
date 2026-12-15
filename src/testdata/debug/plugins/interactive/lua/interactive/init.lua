-- Interactive fixture for keys, floating windows, completion, extmarks and
-- statusline probes.
local M = {}

function M.open_float(text)
    local buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, { text or "hello float", "second line" })
    local win = vim.api.nvim_open_win(buf, true, {
        relative = "editor",
        anchor = "NW",
        row = 2,
        col = 3,
        width = 24,
        height = 2,
        border = "single",
    })
    vim.g.interactive_float_win = win
    return win
end

function M.add_virtual_text(text, priority)
    local ns = vim.api.nvim_create_namespace("interactive_virt")
    local id = vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {
        virt_text = { { text or "virt", "Comment" } },
        priority = priority or 10,
    })
    return id
end

function M.add_plain_mark()
    local ns = vim.api.nvim_create_namespace("interactive_plain")
    return vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {})
end

function M.close_pum()
    vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes("<Esc>", true, false, true), "n", false)
end

return M
