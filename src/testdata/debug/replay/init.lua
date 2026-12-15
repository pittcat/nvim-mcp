-- Fixture with a duplicated BufWritePre registration. Saving once runs both
-- callbacks, which a single registration would not.
vim.g.replay_fixture = true

local group = vim.api.nvim_create_augroup("ReplayFixture", { clear = true })
local function first()
    vim.g.write_count_a = (vim.g.write_count_a or 0) + 1
end
local function second()
    vim.g.write_count_b = (vim.g.write_count_b or 0) + 1
end
vim.api.nvim_create_autocmd("BufWritePre", { group = group, pattern = "*", callback = first })
vim.api.nvim_create_autocmd("BufWritePre", { group = group, pattern = "*", callback = second })
