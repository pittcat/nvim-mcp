-- user_config fixture that loads a plugin from the seeded XDG data directory.
vim.g.user_lazy_fixture = true
local lazy_root = vim.fn.stdpath("data") .. "/lazy"
vim.opt.runtimepath:prepend(lazy_root .. "/fake-a")
local ok, mod = pcall(require, "fake_a")
vim.g.user_lazy_plugin_loaded = ok and mod.value or false
