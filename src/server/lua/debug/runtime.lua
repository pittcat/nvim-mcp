-- Runtime paths, module candidates and plugin state. Read-only: modules are
-- never required and plugins are never loaded by this probe.
local params = vim.json.decode(...)
local warnings = {}

local function opt(value)
    if value == nil or value == vim.NIL then
        return nil
    end
    return value
end

local function fail(code, message)
    return { error = { code = code, message = message } }
end

local function runtimepath()
    local list = {}
    for _, dir in ipairs(vim.opt.runtimepath:get()) do
        table.insert(list, dir)
    end
    return list
end

local function loaded_scripts()
    local scripts = {}
    for line in vim.fn.execute("scriptnames"):gmatch("[^\n]+") do
        local id, path = line:match("^%s*(%d+): (.*)$")
        if id then
            table.insert(scripts, { sid = tonumber(id), path = path })
        end
    end
    return scripts
end

local function module_candidates(module, rtp)
    local modpath = module:gsub("%.", "/")
    local candidates = {}
    for index, dir in ipairs(rtp) do
        for _, suffix in ipairs({ ".lua", "/init.lua" }) do
            local file = ("%s/lua/%s%s"):format(dir, modpath, suffix)
            if vim.fn.filereadable(file) == 1 then
                table.insert(candidates, {
                    module = module,
                    path = file,
                    runtimepath_index = index,
                    source = "observed",
                    basis = "filereadable on the runtimepath",
                })
            end
        end
    end
    return candidates
end

local function runtime(request)
    local rtp = runtimepath()
    local data = {
        runtimepath = rtp,
        package_path = package.path,
        loaded_scripts = loaded_scripts(),
        candidates = {},
        source = "observed",
        basis = "runtimepath, package.path, :scriptnames and package.loaded",
    }

    local module = opt(request.module)
    if module then
        data.module = module
        data.candidates = module_candidates(module, rtp)
        local cached = rawget(package.loaded, module) ~= nil
        data.loaded = cached
        if cached then
            if #data.candidates == 0 then
                data.loaded_source = {
                    source = "unknown",
                    basis = "package.loaded has the module but no file evidence was found",
                }
                table.insert(
                    warnings,
                    "the module is cached but no file was found on the runtimepath; only candidates are reported"
                )
            elseif #data.candidates == 1 then
                data.loaded_source = {
                    source = "inferred",
                    basis = "the only runtimepath candidate",
                    path = data.candidates[1].path,
                }
            else
                data.loaded_source = {
                    source = "unknown",
                    basis = "several runtimepath candidates; the cached module cannot be tied to one file",
                }
            end
        end
        data.package_path_hit = package.searchpath(module, package.path) or vim.NIL
    else
        local filter = opt(request.filter)
        for name in pairs(package.loaded) do
            if type(name) == "string" and (not filter or name:find(filter, 1, true)) then
                table.insert(data.candidates, {
                    module = name,
                    loaded = true,
                    source = "observed",
                    basis = "package.loaded",
                })
            end
        end
        table.sort(data.candidates, function(a, b)
            return a.module < b.module
        end)
        data.mode = "loaded_modules"
    end
    return { data = data, warnings = warnings }
end

local function plugin_list()
    local rtp = runtimepath()
    local data = { plugins = {}, source = "observed" }
    local config, reason = lazy.manager()

    if config then
        local errors, errors_reason = lazy.errors()
        local errors_by_plugin = {}
        for _, entry in ipairs(errors) do
            errors_by_plugin[entry.plugin] = errors_by_plugin[entry.plugin] or {}
            table.insert(errors_by_plugin[entry.plugin], entry.error)
        end

        local dependents = {}
        local names = {}
        for name, plugin in pairs(config.plugins) do
            table.insert(names, name)
            for _, dependency in ipairs(lazy.dependency_names(plugin)) do
                dependents[dependency] = dependents[dependency] or {}
                table.insert(dependents[dependency], name)
            end
        end
        table.sort(names)

        data.manager = {
            name = "lazy.nvim",
            version = lazy.version(),
            plugins_seen = #names,
            errors = { available = errors_reason == nil, reason = errors_reason, entries = errors },
            source = "observed",
            basis = "package.loaded['lazy.core.config']",
        }
        return data,
            names,
            function(name)
                return lazy.plugin_record(config.plugins[name], dependents, errors_by_plugin)
            end
    end

    data.manager = { name = "none", source = "observed", basis = reason }
    table.insert(
        warnings,
        "no supported plugin manager table was found; native directory information is reported and load state is unknown"
    )
    local native = lazy.native_plugins(rtp)
    local names = {}
    local by_name = {}
    for _, record in ipairs(native) do
        table.insert(names, record.name)
        by_name[record.name] = record
    end
    table.sort(names)
    return data, names, function(name)
        return by_name[name]
    end
end

local function plugin(request)
    local name = opt(request.name)
    local filter = opt(request.filter)
    local data, names, record_for = plugin_list()

    for _, plugin_name in ipairs(names) do
        if (not name or plugin_name == name) and (not filter or plugin_name:find(filter, 1, true)) then
            table.insert(data.plugins, record_for(plugin_name))
        end
    end
    if name and #data.plugins == 0 then
        table.insert(warnings, "no plugin with this name was found in the manager table or on the runtimepath")
    end
    return { data = data, warnings = warnings }
end

local MAX_MODULES = 5000

local function collect_plugins()
    local data, names, record_for = plugin_list()
    local records = {}
    for _, plugin_name in ipairs(names) do
        table.insert(records, record_for(plugin_name))
    end
    return { data = records, warnings = warnings }
end

local function collect_modules()
    local records = {}
    local names = {}
    for name in pairs(package.loaded) do
        if type(name) == "string" then
            table.insert(names, name)
        end
    end
    table.sort(names)
    local partial = #names > MAX_MODULES
    for index, name in ipairs(names) do
        if index > MAX_MODULES then
            break
        end
        table.insert(records, { module = name, loaded = true, source = "observed", basis = "package.loaded" })
    end
    return { data = { records = records, partial = partial }, warnings = warnings }
end

local function collect_runtimepath()
    return {
        data = {
            {
                name = "runtimepath",
                scope = "global",
                paths = runtimepath(),
                source = "observed",
                basis = "vim.opt.runtimepath",
            },
        },
        warnings = warnings,
    }
end

local op = opt(params.op) or "runtime"
if op == "runtime" then
    return runtime(params)
elseif op == "plugin" then
    return plugin(params)
elseif op == "collect_plugins" then
    return collect_plugins()
elseif op == "collect_modules" then
    return collect_modules()
elseif op == "collect_runtimepath" then
    return collect_runtimepath()
end
return fail("invalid_params", "unknown op: " .. tostring(op))
