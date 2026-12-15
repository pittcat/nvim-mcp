-- Local sample of the tables lazy.nvim leaves in package.loaded.
-- Source: hand-written fixture (sample-1), not upstream lazy.nvim.
local M = {
    version = "sample-1",
    plugins = {},
}

M.plugins["alpha"] = {
    name = "alpha",
    dir = "/plugins/alpha",
    lazy = true,
    event = "VeryLazy",
    dependencies = { { name = "delta" } },
    _ = { installed = true },
}
M.plugins["beta"] = {
    name = "beta",
    dir = "/plugins/beta",
    lazy = false,
    cmd = "Beta",
    _ = { installed = true, loaded = 12345 },
}
M.plugins["gamma"] = {
    name = "gamma",
    dir = "/plugins/gamma-missing",
    lazy = true,
    ft = "lua",
    _ = {},
}
M.plugins["delta"] = {
    name = "delta",
    dir = "/plugins/delta",
    lazy = true,
    cond = function()
        return true
    end,
    _ = { installed = true },
}
M.plugins["loop1"] = {
    name = "loop1",
    dir = "/plugins/loop1",
    dependencies = { { name = "loop2" } },
    _ = { installed = true },
}
M.plugins["loop2"] = {
    name = "loop2",
    dir = "/plugins/loop2",
    dependencies = { { name = "loop1" } },
    _ = { installed = true },
}

return M
