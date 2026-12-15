-- Controlled reload for plugin development (R8).
--
-- Input (one JSON argument):
--   plugin_dirs: array of plugin root directories
--   module_prefixes: array of module prefixes to clear from package.loaded
--   setup: optional { module = "...", config = <json value> } to call once
--
-- Output: { data = { reloaded = [...], skipped = [...], errors = [...] } }
-- Errors are reported per item; the rest of the reload still runs.
local params = vim.json.decode(...)
local plugin_dirs = params.plugin_dirs or {}
local module_prefixes = params.module_prefixes or {}
local setup = params.setup
if setup == vim.NIL then
    setup = nil
end

local reloaded, skipped, errors = {}, {}, {}
local scripts_executed = {}
local setup_applied = false
local warnings = {}

local function add(list, entry)
    table.insert(list, entry)
end

local function exists_dir(path)
    return vim.fn.isdirectory(path) == 1
end

local function module_name_from_file(root, file)
    local prefix = root .. "/lua/"
    local rel = file:sub(#prefix + 1)
    rel = rel:gsub("%.lua$", "")
    if rel:sub(-5) == "/init" then
        rel = rel:sub(1, -6)
    end
    return (rel:gsub("/", "."))
end

local function module_candidates(root)
    local names = {}
    for _, file in ipairs(vim.fn.glob(root .. "/lua/**/*.lua", false, true)) do
        local name = module_name_from_file(root, file)
        if name ~= "" then
            names[name] = true
        end
    end
    return names
end

local function scripts_for(root)
    local files = {}
    local patterns = {
        "/plugin/**/*.lua",
        "/plugin/**/*.vim",
        "/after/plugin/**/*.lua",
        "/after/plugin/**/*.vim",
    }
    for _, pattern in ipairs(patterns) do
        local matched = vim.fn.glob(root .. pattern, false, true)
        table.sort(matched)
        for _, file in ipairs(matched) do
            table.insert(files, file)
        end
    end
    return files
end

local valid_dirs = {}
for _, dir in ipairs(plugin_dirs) do
    if exists_dir(dir) then
        table.insert(valid_dirs, dir)
    else
        add(skipped, { type = "plugin_dir", name = dir, reason = "directory not found" })
    end
end

local candidates = {}
for _, dir in ipairs(valid_dirs) do
    for name in pairs(module_candidates(dir)) do
        candidates[name] = true
    end
end

local function matches_prefix(key)
    for _, prefix in ipairs(module_prefixes) do
        if key == prefix or key:sub(1, #prefix + 1) == prefix .. "." then
            return true
        end
    end
    return false
end

local loaded_keys = {}
for key in pairs(package.loaded) do
    table.insert(loaded_keys, key)
end
table.sort(loaded_keys)

local cleared = {}
for _, key in ipairs(loaded_keys) do
    if candidates[key] or matches_prefix(key) then
        package.loaded[key] = nil
        cleared[key] = true
        add(reloaded, { type = "module", name = key })
    end
end

for _, prefix in ipairs(module_prefixes) do
    local matched = false
    for key in pairs(cleared) do
        if key == prefix or key:sub(1, #prefix + 1) == prefix .. "." then
            matched = true
            break
        end
    end
    if not matched then
        add(skipped, {
            type = "module_prefix",
            name = prefix,
            reason = "no loaded module matched the prefix",
        })
    end
end

for _, dir in ipairs(valid_dirs) do
    for _, file in ipairs(scripts_for(dir)) do
        local ok, err
        if file:match("%.lua$") then
            ok, err = pcall(dofile, file)
        else
            ok, err = pcall(vim.cmd, "source " .. vim.fn.fnameescape(file))
        end
        if ok then
            add(reloaded, { type = "script", name = file })
            table.insert(scripts_executed, file)
        else
            add(errors, { type = "script", name = file, error = tostring(err) })
        end
    end
end

if setup ~= nil and type(setup) == "table" and type(setup.module) == "string" then
    local ok, mod = pcall(require, setup.module)
    if not ok then
        add(errors, { type = "setup", name = setup.module, error = tostring(mod) })
    elseif type(mod) ~= "table" or type(mod.setup) ~= "function" then
        add(errors, {
            type = "setup",
            name = setup.module,
            error = "module does not expose setup()",
        })
    else
        local config = setup.config
        if config == vim.NIL then
            config = nil
        end
        local called, err = pcall(mod.setup, config)
        if called then
            setup_applied = true
            add(reloaded, { type = "setup", name = setup.module })
        else
            add(errors, { type = "setup", name = setup.module, error = tostring(err) })
        end
    end
else
    add(skipped, {
        type = "setup",
        name = "",
        reason = "not requested; setup is only replayed when explicit arguments are supplied",
    })
end

if #scripts_executed > 0 then
    table.insert(
        warnings,
        "plugin scripts were re-executed, but script execution does not prove setup took effect: "
            .. "global load guards (for example vim.g.loaded_* or plugin-specific flags) may still be set. "
            .. "Do not bulk-delete unrelated user globals; use an explicit setup call or rebuild the instance when setup must re-run."
    )
end

return {
    data = {
        reloaded = reloaded,
        skipped = skipped,
        errors = errors,
        scripts_executed = scripts_executed,
        setup_applied = setup_applied,
        warnings = warnings,
    },
}
