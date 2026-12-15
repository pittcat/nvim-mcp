-- Fixture for mapping, option, autocommand and command origin checks.
vim.g.debug_config_fixture = true
vim.g.mapleader = " "
vim.opt.shiftwidth = 4
vim.opt.tabstop = 8

vim.keymap.set("n", "gd", "<Cmd>echo 'global gd'<CR>", { desc = "global gd" })
vim.keymap.set("n", "gD", "<Cmd>echo 'global gD'<CR>", { desc = "global gD" })

local group = vim.api.nvim_create_augroup("DebugFixture", { clear = true })
vim.api.nvim_create_autocmd("BufWritePre", {
    group = group,
    pattern = "*",
    desc = "first save callback",
    callback = function()
        vim.g.write_pre_a = (vim.g.write_pre_a or 0) + 1
    end,
})
vim.api.nvim_create_autocmd("BufWritePre", {
    group = group,
    pattern = "*",
    desc = "second save callback",
    callback = function()
        vim.g.write_pre_b = (vim.g.write_pre_b or 0) + 1
    end,
})
vim.api.nvim_create_autocmd("User", {
    group = group,
    pattern = "DebugFixtureEvent",
    desc = "user event callback",
    callback = function()
        vim.g.user_event = (vim.g.user_event or 0) + 1
    end,
})

vim.api.nvim_create_user_command("DebugGlobal", "let g:debug_global_ran = 1", { desc = "global command" })
vim.api.nvim_create_user_command("DebugBoth", "let g:debug_global_ran = 1", { desc = "global both" })
vim.api.nvim_buf_create_user_command(0, "DebugBoth", "let g:debug_buffer_ran = 1", { desc = "buffer both" })
