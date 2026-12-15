-- Fixture for runtime and plugin state checks.
local here = vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":h")
vim.opt.runtimepath:prepend(here .. "/rtp-a")
vim.opt.runtimepath:prepend(here .. "/rtp-b")
vim.opt.runtimepath:prepend(here .. "/lazy-sample")

-- The manager tables a real lazy.nvim leaves in package.loaded. The sample is
-- a local fixture, not upstream lazy.nvim.
require("lazy.core.config")
require("lazy.core.util")

-- A module that is cached without any file on the runtimepath.
package.loaded["ghost"] = {}
