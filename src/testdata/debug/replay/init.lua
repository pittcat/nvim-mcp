-- Fixture with a duplicated BufWritePre registration. Saving once runs both
-- callbacks, which a single registration would not. The effect is observable
-- through a structured option probe (tabstop), without writing Lua in requests.
vim.g.replay_fixture = true
vim.bo.softtabstop = 0

local group = vim.api.nvim_create_augroup("ReplayFixture", { clear = true })
local function first()
    vim.bo.softtabstop = (vim.bo.softtabstop or 0) + 1
end
local function second()
    vim.bo.softtabstop = (vim.bo.softtabstop or 0) + 1
end
vim.api.nvim_create_autocmd("BufWritePre", { group = group, pattern = "*", callback = first })
vim.api.nvim_create_autocmd("BufWritePre", { group = group, pattern = "*", callback = second })
