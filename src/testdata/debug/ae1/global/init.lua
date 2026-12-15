-- AE1 fixture: only the global gd mapping (the restored state).
vim.opt.tabstop = 8
vim.opt.swapfile = false
vim.keymap.set("n", "gd", "<Cmd>echo 'global gd'<CR>", { desc = "global gd" })
local buf = vim.api.nvim_create_buf(true, false)
vim.api.nvim_buf_set_name(buf, "main.go")
vim.api.nvim_set_current_buf(buf)
