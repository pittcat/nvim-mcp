-- Plugin list for bisect trials. Every entry is a local, fixed fixture.
local here = vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":h")

return {
    { name = "plugin_a", dir = here .. "/bisect/plugin-a", module = "plugin_a" },
    { name = "plugin_b", dir = here .. "/bisect/plugin-b", module = "plugin_b" },
    { name = "plugin_c", dir = here .. "/bisect/plugin-c", module = "plugin_c" },
}
