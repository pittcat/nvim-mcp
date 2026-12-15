-- Bisect fixture: plugin B conflicts with plugin A when both are loaded.
-- The conflict changes an option so structured probes can observe it.
vim.g.plugin_b = true
vim.o.tabstop = vim.g.plugin_a == true and 2 or 8
return {}
