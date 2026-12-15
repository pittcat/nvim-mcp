-- AE1 fixture: global gd plus a buffer-local gd override on main.go.
vim.opt.tabstop = 8
vim.opt.swapfile = false
vim.keymap.set("n", "gd", "<Cmd>echo 'global gd'<CR>", { desc = "global gd" })
local buf = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(buf, "main.go")
vim.api.nvim_set_current_buf(buf)
vim.keymap.set("n", "gd", "<Cmd>echo 'local gd'<CR>", { buffer = buf, desc = "buffer-local gd" })
