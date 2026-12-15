-- Key mappings used by input tests.
local function open_float()
    require("interactive").open_float("hello float")
end

vim.keymap.set("n", "<CR>", open_float, { desc = "Open the fixture float" })

local initialized = false
local function setup_complete()
    if initialized then
        return
    end
    initialized = true
    vim.opt.completeopt = { "menuone", "menu", "noselect" }
end

vim.api.nvim_create_user_command("InteractiveComplete", function()
    setup_complete()
    vim.api.nvim_buf_set_lines(0, 0, -1, false, { "" })
    vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes("i", true, false, true), "n", false)
end, {})
