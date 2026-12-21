-- Read-only context and reviewed plugin adapter probes for the diagnose tool.
-- Nothing is loaded, executed, mutated or registered.
local params = vim.json.decode(...)
local op = params.op
local warnings = {}

local function opt(value)
    if value == nil or value == vim.NIL then
        return nil
    end
    return value
end

local function opt_id(value)
    value = opt(value)
    if type(value) ~= "number" then
        return nil
    end
    return math.floor(value)
end

local function fail(code, message)
    return { error = { code = code, message = message } }
end

local function buffer_name(buf)
    local name = vim.api.nvim_buf_get_name(buf)
    if name == "" then
        return nil
    end
    return name
end

local function resolve_target(request)
    local win = opt_id(request.window)
    local buf = opt_id(request.buffer)
    if win and not vim.api.nvim_win_is_valid(win) then
        return nil, nil, "window is not valid: " .. tostring(win)
    end
    if buf and not vim.api.nvim_buf_is_valid(buf) then
        return nil, nil, "buffer is not valid: " .. tostring(buf)
    end
    if win and buf and vim.api.nvim_win_get_buf(win) ~= buf then
        return nil, nil, ("window %d does not show buffer %d (conflicting target)"):format(win, buf)
    end
    if win and not buf then
        buf = vim.api.nvim_win_get_buf(win)
    end
    if not win and not buf then
        win = vim.api.nvim_get_current_win()
        buf = vim.api.nvim_get_current_buf()
    end
    if not win then
        for _, candidate in ipairs(vim.api.nvim_list_wins()) do
            if vim.api.nvim_win_get_buf(candidate) == buf then
                win = candidate
                break
            end
        end
    end
    if not buf then
        buf = vim.api.nvim_get_current_buf()
    end
    return win, buf, nil
end

local function context(request)
    local win, buf, err = resolve_target(request)
    if err then
        return fail("conflicting_target", err)
    end
    local target_win_valid = win ~= nil and vim.api.nvim_win_is_valid(win)
    local target_buf_valid = buf ~= nil and vim.api.nvim_buf_is_valid(buf)
    local relation_ok = target_win_valid and target_buf_valid
        and vim.api.nvim_win_get_buf(win) == buf
    local version = vim.version()
    return {
        data = {
            pid = vim.fn.getpid(),
            version = string.format("%d.%d.%d", version.major, version.minor, version.patch),
            cwd = vim.fn.getcwd(),
            current_win = vim.api.nvim_get_current_win(),
            current_buf = vim.api.nvim_get_current_buf(),
            current_tab = vim.api.nvim_get_current_tabpage(),
            mode = vim.api.nvim_get_mode().mode,
            target = {
                window = win,
                buffer = buf,
                window_valid = target_win_valid,
                buffer_valid = target_buf_valid,
                relation_ok = relation_ok,
                changedtick = target_buf_valid and vim.api.nvim_buf_get_changedtick(buf) or nil,
                name = target_buf_valid and buffer_name(buf) or nil,
                filetype = target_buf_valid and vim.bo[buf].filetype or nil,
            },
            focus = {
                window = vim.api.nvim_get_current_win(),
                buffer = vim.api.nvim_get_current_buf(),
                is_target_window = win ~= nil and vim.api.nvim_get_current_win() == win,
                is_target_buffer = buf ~= nil and vim.api.nvim_get_current_buf() == buf,
            },
            source = "observed",
            basis = "nvim_get_current_win/buf/tabpage, nvim_get_mode and nvim_buf_get_changedtick",
        },
        warnings = warnings,
    }
end

local function scalar(value)
    local kind = type(value)
    if kind == "string" or kind == "number" or kind == "boolean" then
        return { known = true, value = value }
    end
    return { known = false, type = kind }
end

local function raw_scalar(root, key)
    if type(root) ~= "table" then
        return { known = false, type = "missing" }
    end
    local value = rawget(root, key)
    if value == nil then
        return { known = false, type = "missing" }
    end
    return scalar(value)
end

local function plugin_layers(request)
    local module = opt(request.module)
    if type(module) ~= "string" or module == "" then
        return fail("invalid_params", "module is required")
    end
    -- Reviewed fixture adapter only. Unknown modules report gaps in all four
    -- layers instead of reading arbitrary tables or invoking metamethods.
    if module ~= "diagnosis_fixture" then
        return {
            data = {
                module = module,
                adapter = "none",
                supported = false,
                layers = {
                    default = { known = false, reason = "no reviewed adapter for this module" },
                    user = { known = false, reason = "no reviewed adapter for this module" },
                    cache = { known = false, reason = "no reviewed adapter for this module" },
                    effective = { known = false, reason = "no reviewed adapter for this module" },
                },
                dependencies = { known = false, reason = "no reviewed adapter for this module" },
                source = "unknown",
                basis = "reviewed adapters only; unknown modules are never traversed",
            },
            warnings = { "no reviewed configuration adapter exists for this module" },
        }
    end
    local root = rawget(package.loaded, module)
    if type(root) ~= "table" then
        return {
            data = {
                module = module,
                adapter = "diagnosis_fixture/v1",
                supported = true,
                loaded = false,
                layers = {
                    default = { known = false, reason = "module is not loaded" },
                    user = { known = false, reason = "module is not loaded" },
                    cache = { known = false, reason = "module is not loaded" },
                    effective = { known = false, reason = "module is not loaded" },
                },
                dependencies = { known = false, reason = "module is not loaded" },
                source = "observed",
                basis = "rawget(package.loaded, module); the module was not required",
            },
            warnings = { "module is not loaded; configuration layers are unknown" },
        }
    end
    local config = rawget(root, "config")
    local layers = {
        default = raw_scalar(config, "default"),
        user = raw_scalar(config, "user"),
        cache = raw_scalar(config, "cache"),
        effective = raw_scalar(config, "effective"),
    }
    local backend = raw_scalar(root, "backend")
    local dependency = raw_scalar(root, "dependency_loaded")
    if type(config) ~= "table" then
        for _, name in ipairs({ "default", "user", "cache", "effective" }) do
            layers[name] = { known = false, reason = "config table is missing" }
        end
    end
    return {
        data = {
            module = module,
            adapter = "diagnosis_fixture/v1",
            supported = true,
            loaded = true,
            layers = layers,
            backend = backend,
            dependencies = dependency,
            source = "observed",
            basis = "rawget on package.loaded['diagnosis_fixture'].config and backend; no metamethod calls",
        },
        warnings = warnings,
    }
end

if op == "context" then
    return context(params)
elseif op == "plugin_layers" then
    return plugin_layers(params)
end
return fail("invalid_params", "unknown op: " .. tostring(op))
