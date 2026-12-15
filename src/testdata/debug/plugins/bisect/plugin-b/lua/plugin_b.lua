-- Bisect fixture: plugin B conflicts with plugin A when both are loaded.
vim.g.plugin_b = true
vim.g.conflict = vim.g.plugin_a == true
return {}
