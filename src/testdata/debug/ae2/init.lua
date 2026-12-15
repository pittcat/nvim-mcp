-- AE2 fixture: two registered BufWritePre callbacks plus one failing callback.
-- The two counters use a buffer option so a structured assertion can prove
-- that one event executed both registrations.
vim.bo.softtabstop = 0
vim.api.nvim_create_augroup("ProfileFixture", { clear = true })
vim.api.nvim_create_autocmd("BufWritePre", {
    group = "ProfileFixture",
    pattern = "*",
    callback = function()
        vim.bo.softtabstop = (vim.bo.softtabstop or 0) + 1
    end,
})
vim.api.nvim_create_autocmd("BufWritePre", {
    group = "ProfileFixture",
    pattern = "*",
    callback = function()
        vim.bo.softtabstop = (vim.bo.softtabstop or 0) + 1
    end,
})
vim.api.nvim_create_autocmd("BufWritePre", {
    group = "ProfileFixture",
    pattern = "*",
    callback = function()
        error("boom")
    end,
})
