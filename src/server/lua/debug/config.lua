-- Origins of mappings, options, autocommands and user commands. Read-only:
-- the current window is never switched and nothing is executed.
local params = vim.json.decode(...)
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

local script_names = nil

local function script_name(sid)
    if not sid or sid == 0 then
        return nil
    end
    if not script_names then
        script_names = {}
        for line in vim.fn.execute("scriptnames"):gmatch("[^\n]+") do
            local id, path = line:match("^%s*(%d+): (.*)$")
            if id then
                script_names[tonumber(id)] = path
            end
        end
    end
    return script_names[sid]
end

local function function_info(fn)
    if type(fn) ~= "function" then
        return nil
    end
    local info = debug.getinfo(fn, "S")
    if not info then
        return { source = "unknown", line = nil, known = false }
    end
    local source = info.source or ""
    if source:sub(1, 1) == "@" then
        source = source:sub(2)
    end
    local line = info.linedefined
    if not line or line < 0 then
        line = nil
    end
    return {
        source = source ~= "" and source or "unknown",
        line = line,
        known = source ~= "" and line ~= nil,
        basis = "debug.getinfo",
    }
end

local function buffer_scope(buf)
    local name = vim.api.nvim_buf_get_name(buf)
    if name == "" then
        return "buffer:<unnamed>"
    end
    return "buffer:" .. vim.fn.fnamemodify(name, ":p")
end

-- Resolve the window and buffer a query is about. A window and a buffer that
-- do not belong together are a conflicting target.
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
    return win, buf, nil
end

local function normalize_lhs(lhs)
    local ok, value = pcall(vim.api.nvim_replace_termcodes, lhs, true, true, true)
    return ok and value or lhs
end

local MODES = { n = true, i = true, v = true, x = true, s = true, o = true, c = true, t = true }

local function mapping_record(map, scope, buf, mode)
    local sid = map.sid or map.script
    return {
        scope = scope,
        buffer = buf,
        mode = mode,
        lhs = map.lhs,
        rhs = map.rhs,
        noremap = map.noremap == true or map.noremap == 1,
        silent = map.silent == true or map.silent == 1,
        nowait = map.nowait == true or map.nowait == 1,
        expr = map.expr == true or map.expr == 1,
        desc = map.desc,
        registered_at = {
            script = script_name(sid),
            line = map.lnum,
            sid = sid,
        },
        definition = function_info(map.callback),
        source = "observed",
        basis = "nvim_get_keymap / nvim_buf_get_keymap",
    }
end

local function keymap(request)
    local mode = opt(request.mode)
    if type(mode) ~= "string" or not MODES[mode] then
        return fail("invalid_params", "mode must be one of n, i, v, x, s, o, c, t")
    end
    local win, buf, err = resolve_target(request)
    if err then
        return fail("conflicting_target", err)
    end
    local lhs = opt(request.lhs)
    local wanted = lhs and normalize_lhs(lhs) or nil

    local definitions = {}
    for _, map in ipairs(vim.api.nvim_get_keymap(mode)) do
        if not wanted or normalize_lhs(map.lhs) == wanted then
            table.insert(definitions, mapping_record(map, "global", nil, mode))
        end
    end
    for _, map in ipairs(vim.api.nvim_buf_get_keymap(buf, mode)) do
        if not wanted or normalize_lhs(map.lhs) == wanted then
            table.insert(definitions, mapping_record(map, buffer_scope(buf), buf, mode))
        end
    end

    local data = {
        mode = mode,
        lhs = lhs,
        context = {
            window = win,
            buffer = buf,
            buffer_name = vim.api.nvim_buf_get_name(buf),
            scope = buffer_scope(buf),
        },
        definitions = definitions,
        candidates = {},
        source = "observed",
        basis = "nvim_get_keymap and nvim_buf_get_keymap for the target buffer",
    }

    if wanted then
        -- The effective mapping is what maparg() reports in the target window.
        local effective = nil
        if win then
            local ok, result = pcall(vim.api.nvim_win_call, win, function()
                return vim.fn.maparg(lhs, mode, false, true)
            end)
            if ok and type(result) == "table" and next(result) ~= nil then
                local sid = result.sid
                effective = {
                    scope = (result.buffer == 1) and buffer_scope(buf) or "global",
                    lhs = result.lhs,
                    rhs = result.rhs,
                    noremap = result.noremap == 1,
                    silent = result.silent == 1,
                    nowait = result.nowait == 1,
                    expr = result.expr == 1,
                    desc = result.desc,
                    registered_at = { script = script_name(sid), line = result.lnum, sid = sid },
                    definition = function_info(result.callback),
                    source = "observed",
                    basis = "vim.fn.maparg evaluated with nvim_win_call on the target window",
                }
            end
        else
            for _, def in ipairs(definitions) do
                if def.scope ~= "global" then
                    effective = {
                        scope = def.scope,
                        lhs = def.lhs,
                        rhs = def.rhs,
                        desc = def.desc,
                        source = "inferred",
                        basis = "the buffer is not shown in any window; buffer-local definitions shadow global ones",
                    }
                    break
                end
            end
            if not effective and #definitions > 0 then
                local def = definitions[1]
                effective = {
                    scope = def.scope,
                    lhs = def.lhs,
                    rhs = def.rhs,
                    desc = def.desc,
                    source = "inferred",
                    basis = "the buffer is not shown in any window; only the global definition is known",
                }
            end
        end
        data.effective = effective or vim.NIL
        if effective == nil then
            table.insert(warnings, "no mapping is defined for this mode and key in the target context")
        end

        -- Visible candidates: the same key in other buffers.
        local seen = 0
        local matched = 0
        for _, other in ipairs(vim.api.nvim_list_bufs()) do
            if other ~= buf and vim.api.nvim_buf_is_valid(other) then
                for _, map in ipairs(vim.api.nvim_buf_get_keymap(other, mode)) do
                    if normalize_lhs(map.lhs) == wanted then
                        matched = matched + 1
                        if seen < 20 then
                            seen = seen + 1
                            table.insert(data.candidates, mapping_record(map, buffer_scope(other), other, mode))
                        end
                    end
                end
            end
        end
        if matched > seen then
            table.insert(
                warnings,
                ("candidate list was limited to %d of %d mappings; narrow the query or inspect the buffers directly"):format(
                    seen,
                    matched
                )
            )
        end
    end

    return { data = data, warnings = warnings }
end

local function option(request)
    local name = opt(request.name)
    if type(name) ~= "string" or name == "" then
        return fail("invalid_params", "name is required")
    end
    local win, buf, err = resolve_target(request)
    if err then
        return fail("conflicting_target", err)
    end
    -- The API takes a window or a buffer, never both, and refuses the wrong
    -- one for the option scope. Pick by scope and fall back to the other.
    local base_ok, base = pcall(vim.api.nvim_get_option_info2, name, {})
    if not base_ok then
        return fail("unknown_option", tostring(base))
    end
    local option_scope = base.scope or ""
    local attempts = {}
    if option_scope:find("win") and win then
        attempts = { { win = win }, { buf = buf } }
    elseif option_scope:find("buf") then
        attempts = { { buf = buf }, win and { win = win } or nil }
    else
        attempts = { win and { win = win } or { buf = buf }, {} }
    end
    local info = nil
    local last_error = nil
    local value = nil
    local value_known = false
    for _, attempt in ipairs(attempts) do
        if not info then
            local ok, result = pcall(vim.api.nvim_get_option_info2, name, attempt)
            if ok then
                info = result
            else
                last_error = result
            end
        end
        if not value_known then
            local ok, result = pcall(vim.api.nvim_get_option_value, name, attempt)
            if ok then
                value = result
                value_known = true
            end
        end
    end
    if not info then
        return fail("unknown_option", tostring(last_error))
    end
    local global_ok, global_value = pcall(vim.api.nvim_get_option_value, name, {})
    local local_value = nil
    if option_scope:find("global") and option_scope ~= "global" then
        local scope_opts = (option_scope:find("win") and win) and { win = win } or { buf = buf }
        local ok, result = pcall(vim.api.nvim_get_option_value, name, scope_opts)
        if ok then
            local_value = result
        end
    end
    -- A global-local option that was never set for the target keeps the
    -- origin of its global value.
    local origin = info
    if not info.was_set and base.was_set then
        origin = base
    end
    local sid = origin.last_set_sid
    local data = {
        name = name,
        value = value,
        value_known = value_known,
        type = info.type,
        scope = info.scope,
        global_value = global_ok and global_value or nil,
        local_value = local_value,
        was_set = info.was_set,
        last_set = {
            script = script_name(sid),
            line = origin.last_set_linenr,
            sid = sid,
            known = script_name(sid) ~= nil,
            scope = (origin == base) and "global" or "target",
        },
        context = { window = win, buffer = buf, scope = buffer_scope(buf) },
        source = "observed",
        basis = "nvim_get_option_value and nvim_get_option_info2 with the target window or buffer",
    }
    return { data = data, warnings = warnings }
end

local function autocmd_record(au)
    local scope = "global"
    local buffer = nil
    if au.buflocal and au.buffer then
        buffer = au.buffer
        scope = buffer_scope(au.buffer)
    end
    return {
        group = au.group_name or "",
        event = au.event,
        pattern = au.pattern or "",
        scope = scope,
        buffer = buffer,
        once = au.once == true,
        desc = au.desc,
        command = au.command,
        definition = function_info(au.callback),
        source = "observed",
        basis = "nvim_get_autocmds",
    }
end

local function autocmd(request)
    local query = {}
    local event = opt(request.event)
    local group = opt(request.group)
    local buf = opt_id(request.buffer)
    if event then
        query.event = event
    end
    if group then
        query.group = group
    end
    if buf then
        if not vim.api.nvim_buf_is_valid(buf) then
            return fail("invalid_params", "buffer is not valid: " .. tostring(buf))
        end
        query.buffer = buf
    end
    local ok, list = pcall(vim.api.nvim_get_autocmds, query)
    if not ok then
        return fail("invalid_params", tostring(list))
    end
    local definitions = {}
    for _, au in ipairs(list) do
        table.insert(definitions, autocmd_record(au))
    end
    return {
        data = {
            event = event,
            group = group,
            definitions = definitions,
            source = "observed",
            basis = "nvim_get_autocmds; callbacks are described, never run",
        },
        warnings = warnings,
    }
end

-- Values that cannot cross RPC (functions, tables) are described as text.
local function plain(value)
    local kind = type(value)
    if kind == "string" or kind == "number" or kind == "boolean" then
        return value
    end
    if kind == "function" then
        local info = debug.getinfo(value, "S")
        return ("function %s:%s"):format(info and info.short_src or "?", info and tostring(info.linedefined) or "?")
    end
    return tostring(value)
end

local function command_record(name, cmd, scope, buf)
    return {
        name = name,
        scope = scope,
        buffer = buf,
        definition = cmd.definition,
        bang = cmd.bang == true or cmd.bang == 1,
        bar = cmd.bar == true or cmd.bar == 1,
        nargs = plain(cmd.nargs),
        complete = plain(cmd.complete),
        range = plain(cmd.range),
        registered_at = { script = script_name(cmd.script_id), sid = cmd.script_id },
        source = "observed",
        basis = "nvim_get_commands / nvim_buf_get_commands; the command is not executed",
    }
end

local function command(request)
    local name = opt(request.name)
    if type(name) ~= "string" or name == "" then
        return fail("invalid_params", "name is required")
    end
    local buf = opt_id(request.buffer) or vim.api.nvim_get_current_buf()
    if not vim.api.nvim_buf_is_valid(buf) then
        return fail("invalid_params", "buffer is not valid: " .. tostring(buf))
    end
    local definitions = {}
    local global = vim.api.nvim_get_commands({ builtin = false })
    if global[name] then
        table.insert(definitions, command_record(name, global[name], "global", nil))
    end
    local ok, local_commands = pcall(vim.api.nvim_buf_get_commands, buf, { builtin = false })
    if ok and local_commands[name] then
        local record = command_record(name, local_commands[name], buffer_scope(buf), buf)
        record.effective = true
        table.insert(definitions, record)
    end
    if #definitions == 0 then
        table.insert(warnings, "no user command with this name is defined for the target buffer")
    end
    return {
        data = {
            name = name,
            context = { buffer = buf, scope = buffer_scope(buf) },
            definitions = definitions,
            source = "observed",
            basis = "nvim_get_commands and nvim_buf_get_commands",
        },
        warnings = warnings,
    }
end

-- Snapshot collectors. Every record carries a stable scope and no internal IDs.

local function collect_options(request)
    local buf = opt_id(request.buffer) or vim.api.nvim_get_current_buf()
    local win = nil
    for _, candidate in ipairs(vim.api.nvim_list_wins()) do
        if vim.api.nvim_win_get_buf(candidate) == buf then
            win = candidate
            break
        end
    end
    local records = {}
    for name, info in pairs(vim.api.nvim_get_all_options_info()) do
        local scope = info.scope or ""
        local value_ok, value = pcall(vim.api.nvim_get_option_value, name, {})
        local record = {
            name = name,
            scope = "global",
            type = info.type,
            value = value_ok and value or nil,
            last_set = { script = script_name(info.last_set_sid), line = info.last_set_linenr },
            source = "observed",
            basis = "nvim_get_all_options_info",
        }
        if scope:find("buf") and vim.api.nvim_buf_is_valid(buf) then
            local ok, value = pcall(vim.api.nvim_get_option_value, name, { buf = buf })
            if ok then
                record.buffer_value = value
                record.buffer_scope = buffer_scope(buf)
            end
        end
        if scope:find("win") and win then
            local ok, value = pcall(vim.api.nvim_get_option_value, name, { win = win })
            if ok then
                record.window_value = value
            end
        end
        table.insert(records, record)
    end
    table.sort(records, function(a, b)
        return a.name < b.name
    end)
    return { data = records, warnings = warnings }
end

local function collect_keymaps(request)
    local buf = opt_id(request.buffer) or vim.api.nvim_get_current_buf()
    local records = {}
    for _, mode in ipairs({ "n", "i", "v", "x", "s", "o", "c", "t" }) do
        for _, map in ipairs(vim.api.nvim_get_keymap(mode)) do
            table.insert(records, mapping_record(map, "global", nil, mode))
        end
        if vim.api.nvim_buf_is_valid(buf) then
            for _, map in ipairs(vim.api.nvim_buf_get_keymap(buf, mode)) do
                table.insert(records, mapping_record(map, buffer_scope(buf), buf, mode))
            end
        end
    end
    return { data = records, warnings = warnings }
end

local function collect_commands(request)
    local buf = opt_id(request.buffer) or vim.api.nvim_get_current_buf()
    local records = {}
    local global = vim.api.nvim_get_commands({ builtin = false })
    local names = {}
    for name in pairs(global) do
        table.insert(names, name)
    end
    table.sort(names)
    for _, name in ipairs(names) do
        table.insert(records, command_record(name, global[name], "global", nil))
    end
    if vim.api.nvim_buf_is_valid(buf) then
        local ok, local_commands = pcall(vim.api.nvim_buf_get_commands, buf, { builtin = false })
        if ok then
            local local_names = {}
            for name in pairs(local_commands) do
                table.insert(local_names, name)
            end
            table.sort(local_names)
            for _, name in ipairs(local_names) do
                table.insert(records, command_record(name, local_commands[name], buffer_scope(buf), buf))
            end
        end
    end
    return { data = records, warnings = warnings }
end

local function collect_autocmds()
    local ok, list = pcall(vim.api.nvim_get_autocmds, {})
    if not ok then
        return fail("collect_failed", tostring(list))
    end
    local records = {}
    for _, au in ipairs(list) do
        table.insert(records, autocmd_record(au))
    end
    return { data = records, warnings = warnings }
end

local op = opt(params.op) or "keymap"
if op == "keymap" then
    return keymap(params)
elseif op == "option" then
    return option(params)
elseif op == "autocmd" then
    return autocmd(params)
elseif op == "command" then
    return command(params)
elseif op == "collect_options" then
    return collect_options(params)
elseif op == "collect_keymaps" then
    return collect_keymaps(params)
elseif op == "collect_commands" then
    return collect_commands(params)
elseif op == "collect_autocmds" then
    return collect_autocmds(params)
end
return fail("invalid_params", "unknown op: " .. tostring(op))
