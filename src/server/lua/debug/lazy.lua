-- Read-only view of an already loaded lazy.nvim state. Nothing is required
-- here: the manager tables are read from package.loaded, so a diagnostic never
-- loads the module under investigation.
local lazy = {}

local function plain(value, depth)
    depth = depth or 0
    if depth > 6 then
        return "..."
    end
    local kind = type(value)
    if kind == "function" then
        local info = debug.getinfo(value, "S")
        if info then
            return ("function %s:%s"):format(info.short_src or "?", tostring(info.linedefined))
        end
        return "function"
    elseif kind == "table" then
        local out = {}
        for key, item in pairs(value) do
            out[tostring(key)] = plain(item, depth + 1)
        end
        return out
    end
    return value
end

--- Return the loaded lazy.nvim config table, or nil plus the reason.
function lazy.manager()
    local config = package.loaded["lazy.core.config"]
    if type(config) ~= "table" then
        return nil, "lazy.core.config is not loaded"
    end
    if type(config.plugins) ~= "table" then
        return nil, "lazy.core.config.plugins is missing"
    end
    for _, plugin in pairs(config.plugins) do
        if type(plugin) ~= "table" or type(plugin.name) ~= "string" then
            return nil, "lazy.core.config.plugins entries do not look like plugin specs"
        end
    end
    return config, nil
end

--- Probe known locations for the lazy.nvim version.
function lazy.version()
    local loaded = package.loaded["lazy"]
    local config = package.loaded["lazy.core.config"]
    local candidates = {
        { value = type(loaded) == "table" and loaded.version or nil, basis = "package.loaded['lazy'].version" },
        {
            value = type(config) == "table" and config.version or nil,
            basis = "package.loaded['lazy.core.config'].version",
        },
        { value = vim.g.lazy_version, basis = "vim.g.lazy_version" },
    }
    for _, candidate in ipairs(candidates) do
        if type(candidate.value) == "string" then
            return { value = candidate.value, source = "observed", basis = candidate.basis }
        end
    end
    return {
        value = vim.NIL,
        source = "unknown",
        basis = "no known version field was found on the loaded lazy.nvim tables",
    }
end

--- Errors the manager recorded, when the table exists.
function lazy.errors()
    local util = package.loaded["lazy.core.util"]
    if type(util) ~= "table" or type(util.errors) ~= "table" then
        return {}, "lazy.core.util.errors is not available"
    end
    local list = {}
    for key, entry in pairs(util.errors) do
        if type(entry) == "table" then
            table.insert(list, {
                plugin = tostring(entry.plugin or entry.name or key),
                error = tostring(entry.error or entry.msg or entry[1] or vim.inspect(entry)),
            })
        else
            table.insert(list, { plugin = tostring(key), error = tostring(entry) })
        end
    end
    return list, nil
end

function lazy.dependency_names(plugin)
    local names = {}
    local dependencies = plugin.dependencies
    if type(dependencies) ~= "table" then
        return names
    end
    for _, dependency in ipairs(dependencies) do
        if type(dependency) == "string" then
            table.insert(names, dependency)
        elseif type(dependency) == "table" and type(dependency.name) == "string" then
            table.insert(names, dependency.name)
        end
    end
    return names
end

--- One plugin as declared (triggers) and as recorded (load evidence).
function lazy.plugin_record(plugin, dependents, errors_by_plugin)
    local internal = type(plugin._) == "table" and plugin._ or {}
    local dir = plugin.dir
    local dir_exists = dir ~= nil and vim.fn.isdirectory(dir) == 1
    -- A manager record may store `loaded = false`; only a true value proves
    -- the manager finished loading the plugin.
    local raw_loaded = internal.loaded
    -- lazy.nvim stores a timestamp number (or true) once loaded; false and
    -- nil are not load evidence.
    local manager_loaded = raw_loaded ~= nil and raw_loaded ~= false
    local manager_loaded_false = raw_loaded == false
    -- The module cache is reported separately: a same-named module may be
    -- cached without the plugin having completed setup.
    local raw_module = rawget(package.loaded, plugin.name)
    local module_state
    if raw_module == nil then
        module_state = "missing"
    elseif raw_module == false then
        module_state = "false"
    else
        module_state = "loaded"
    end
    local module_cached = module_state == "loaded"
    local flagged_installed = internal.installed == true

    local status
    if manager_loaded then
        status = "loaded"
    elseif manager_loaded_false then
        status = "not_loaded"
    elseif module_cached then
        status = "module_cached"
    elseif flagged_installed or dir_exists then
        status = "not_loaded"
    elseif dir ~= nil then
        status = "not_installed"
    else
        status = "unknown"
    end

    local triggers = {}
    for _, key in ipairs({ "event", "ft", "cmd", "keys", "cond", "priority" }) do
        if plugin[key] ~= nil then
            triggers[key] = plain(plugin[key])
        end
    end

    return {
        name = plugin.name,
        dir = dir,
        status = status,
        status_basis = "manager loaded record first, module cache reported separately",
        enabled = plugin.enabled ~= false,
        declared_lazy = plugin.lazy == true,
        triggers = triggers,
        dependencies = lazy.dependency_names(plugin),
        dependents = dependents[plugin.name] or {},
        loaded_evidence = {
            manager_loaded_flag = manager_loaded,
            manager_loaded_false = manager_loaded_false,
            manager_loaded_value = raw_loaded == nil and vim.NIL or raw_loaded,
            module_cache = module_state,
            package_loaded = module_cached,
        },
        installed_evidence = {
            manager_installed_flag = flagged_installed,
            directory_exists = dir_exists,
        },
        loaded_at = raw_loaded == nil and vim.NIL or raw_loaded,
        errors = errors_by_plugin[plugin.name] or {},
        source = "observed",
        basis = "lazy.core.config.plugins read from package.loaded",
    }
end

--- Native information used when no supported manager table is present.
function lazy.native_plugins(rtp)
    local list = {}
    local seen = {}
    local on_rtp = {}
    for _, dir in ipairs(rtp) do
        on_rtp[dir] = true
    end

    local function add(path)
        if seen[path] or vim.fn.isdirectory(path) ~= 1 then
            return
        end
        seen[path] = true
        table.insert(list, {
            name = vim.fn.fnamemodify(path, ":t"),
            dir = path,
            status = "unknown",
            on_runtimepath = on_rtp[path] == true,
            source = "observed",
            basis = "runtimepath directories that contain plugin/ or pack/*/start|opt",
        })
    end

    for _, dir in ipairs(rtp) do
        if vim.fn.isdirectory(dir .. "/plugin") == 1 then
            add(dir)
        end
        local ok, packs = false, {}
        if vim.fn.isdirectory(dir .. "/pack") == 1 then
            ok, packs = pcall(vim.fn.readdir, dir .. "/pack")
        end
        if ok then
            for _, pack in ipairs(packs) do
                for _, sub in ipairs({ "start", "opt" }) do
                    local pack_dir = ("%s/pack/%s/%s"):format(dir, pack, sub)
                    local read_ok, plugins = false, {}
                    if vim.fn.isdirectory(pack_dir) == 1 then
                        read_ok, plugins = pcall(vim.fn.readdir, pack_dir)
                    end
                    if read_ok then
                        for _, plugin in ipairs(plugins) do
                            add(("%s/pack/%s/%s/%s"):format(dir, pack, sub, plugin))
                        end
                    end
                end
            end
        end
    end
    return list
end
