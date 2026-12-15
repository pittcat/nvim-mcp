-- Real lazy.nvim setup (upstream copy in this directory) with a few local
-- dummy plugins. Used to verify that the plugin probe reads the real tables.
local here = vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":h")
vim.opt.runtimepath:prepend(here)
local lazy = require("lazy")
local ok, err = pcall(lazy.setup, {
    { name = "dummy_loaded", dir = here .. "/dummy/loaded", lazy = false },
    { name = "dummy_lazy", dir = here .. "/dummy/false", lazy = true, event = "VeryLazy" },
    { name = "dummy_missing", dir = here .. "/dummy/missing", lazy = true },
    { name = "dummy_cached", dir = here .. "/dummy/cached", lazy = true },
}, {
    root = here .. "/root",
    install = { missing = false },
    checker = { enabled = false },
    change_detection = { enabled = false },
})
vim.g.lazy_upstream_setup_ok = ok
vim.g.lazy_upstream_setup_err = ok and "" or tostring(err)
-- A module with the same name as a plugin, cached without plugin init.
package.loaded["dummy_cached"] = {}
