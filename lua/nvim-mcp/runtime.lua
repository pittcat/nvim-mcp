-- Non-blocking Lua call tracing runtime for authorized debug sessions.
--
-- The built-in debug.sethook collector is the P1 default. A pre-existing hook
-- is never replaced. Installation flushes compiled LuaJIT traces so hot loops
-- remain observable; this cost is reported in the coverage metadata. The hook
-- itself only reads Lua debug metadata and appends bounded records through the
-- caller-supplied emit callback. It performs no RPC, file IO, user callback or
-- metatable evaluation.

local M = {}

local MAX_PATH_CACHE = 512
local MAX_STOP_HISTORY = 16

local active_state = nil
local stop_history = {}
local stop_order = {}

local function now_ms()
    if vim.uv and vim.uv.gettimeofday then
        local sec, usec = vim.uv.gettimeofday()
        return sec * 1000 + math.floor((usec or 0) / 1000)
    end
    return os.time() * 1000
end

local function normalize_abs(path, cwd)
    if type(path) ~= "string" or path == "" then
        return nil
    end
    path = path:gsub("\\", "/")
    if path:sub(1, 1) ~= "/" then
        if not cwd or cwd == "" then
            return nil
        end
        path = cwd .. "/" .. path
    end
    local parts = {}
    for part in path:gmatch("[^/]+") do
        if part == ".." then
            if #parts > 0 then
                table.remove(parts)
            end
        elseif part ~= "." and part ~= "" then
            parts[#parts + 1] = part
        end
    end
    return "/" .. table.concat(parts, "/")
end

local function source_path(st, source)
    if type(source) ~= "string" or source:sub(1, 1) ~= "@" then
        return nil, true
    end
    local cached = st.path_cache[source]
    if cached ~= nil then
        return cached or nil, cached == nil
    end
    local raw = source:sub(2)
    local path = normalize_abs(raw, st.cwd)
    if #st.path_cache < MAX_PATH_CACHE and source ~= "" then
        st.path_cache[source] = path or false
    end
    return path, path == nil
end

local function is_traced(st, path)
    if not path then
        return false
    end
    if st.exact[path] then
        return true
    end
    for _, root in ipairs(st.roots) do
        if path == root or path:sub(1, #root + 1) == root .. "/" then
            return true
        end
    end
    return false
end

local function add_path(st, path, as_root)
    if type(path) ~= "string" or path == "" then
        return
    end
    local normalized = normalize_abs(path, st.cwd)
    if not normalized then
        return
    end
    if as_root then
        st.roots[#st.roots + 1] = normalized
    else
        st.exact[normalized] = true
    end
    local real = nil
    if vim.uv and vim.uv.fs_realpath then
        local ok, resolved = pcall(vim.uv.fs_realpath, normalized)
        if ok and type(resolved) == "string" and resolved ~= "" then
            local real_norm = normalize_abs(resolved, st.cwd)
            if real_norm and real_norm ~= normalized then
                real = real_norm
                if as_root then
                    st.roots[#st.roots + 1] = real_norm
                else
                    st.exact[real_norm] = true
                end
            end
        end
    end
    return normalized, real
end

local function add_scoped_path(st, path, as_root, exact, roots)
    if type(path) ~= "string" or path == "" then
        return
    end
    local normalized = normalize_abs(path, st.cwd)
    if not normalized then
        return
    end
    if as_root then
        roots[#roots + 1] = normalized
    else
        exact[normalized] = true
    end
    if vim.uv and vim.uv.fs_realpath then
        local ok, resolved = pcall(vim.uv.fs_realpath, normalized)
        if ok and type(resolved) == "string" and resolved ~= "" then
            local real_norm = normalize_abs(resolved, st.cwd)
            if real_norm and real_norm ~= normalized then
                if as_root then
                    roots[#roots + 1] = real_norm
                else
                    exact[real_norm] = true
                end
            end
        end
    end
end

local function filter_lists(target, keys_file, keys_root)
    local files = {}
    local roots = {}
    if type(target) ~= "table" then
        return files, roots
    end
    for _, key in ipairs(keys_file) do
        if type(target[key]) == "table" then
            files = target[key]
            break
        end
    end
    for _, key in ipairs(keys_root) do
        if type(target[key]) == "table" then
            roots = target[key]
            break
        end
    end
    if #files == 0 and #roots == 0 then
        for _, value in ipairs(target) do
            if type(value) == "string" then
                files[#files + 1] = value
            end
        end
    end
    return files, roots
end

local function compile_filters(filters, cwd)
    local st = {
        cwd = cwd,
        exact = {},
        roots = {},
        var_exact = {},
        var_roots = {},
        path_cache = {},
    }
    local call_filters = filters
    if type(filters) == "table" and type(filters.calls) == "table" then
        call_filters = filters.calls
    end
    local files, roots = filter_lists(call_filters, { "files", "include" }, { "roots", "include_roots" })
    for _, file in ipairs(files) do
        add_scoped_path(st, file, false, st.exact, st.roots)
    end
    for _, root in ipairs(roots) do
        add_scoped_path(st, root, true, st.exact, st.roots)
    end
    if type(filters) == "table" and type(filters.variables) == "table" then
        local var_files, var_roots = filter_lists(
            filters.variables,
            { "files", "include" },
            { "roots", "include_roots" }
        )
        for _, file in ipairs(var_files) do
            add_scoped_path(st, file, false, st.var_exact, st.var_roots)
        end
        for _, root in ipairs(var_roots) do
            add_scoped_path(st, root, true, st.var_exact, st.var_roots)
        end
    end
    local exact_count = 0
    for _ in pairs(st.exact) do
        exact_count = exact_count + 1
    end
    st.exact_count = exact_count
    st.root_count = #st.roots
    return st
end

local MAX_BREAKPOINT_HITS = 16
local MAX_EVICTED_HISTORY = 64
local DENIED_NAME_PARTS = {
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "credential",
    "privatekey",
}

local function normalize_field_name(name)
    if type(name) ~= "string" then
        return ""
    end
    return (name:lower():gsub("[^%w]", ""))
end

local function variable_path_allowed(st, path)
    if not path then
        return false
    end
    if st.var_exact[path] then
        return true
    end
    for _, root in ipairs(st.var_roots) do
        if path == root or path:sub(1, #root + 1) == root .. "/" then
            return true
        end
    end
    return false
end

local function parse_variable_names(filters)
    local names = {}
    if type(filters) == "table" and type(filters.variables) == "table" then
        local vars = filters.variables
        local list = vars.names
        if type(list) ~= "table" then
            list = vars.fields
        end
        if type(list) == "table" then
            for _, name in ipairs(list) do
                if type(name) == "string" and name ~= "" and #names < 64 then
                    names[#names + 1] = name
                end
            end
        end
    end
    return names
end

local function is_denied_name(name)
    local normalized = normalize_field_name(name)
    for _, part in ipairs(DENIED_NAME_PARTS) do
        if normalized:find(part, 1, true) then
            return true
        end
    end
    return false
end

local function value_name_allowed(st, bp, name)
    if type(name) ~= "string" or name == "" or name:sub(1, 1) == "(" then
        return false
    end
    if is_denied_name(name) then
        return false
    end
    if bp and bp.names_count and bp.names_count > 0 then
        return bp.names[name] == true
    end
    return st.allow_names[name] == true
end

local function safe_value(st, ctx, value, depth, path)
    ctx.count = ctx.count + 1
    if ctx.count > st.max_values then
        ctx.value_limit = true
        return { kind = "truncated", reason = "value_limit" }
    end
    if ctx.bytes >= st.max_bytes then
        ctx.byte_limit = true
        return { kind = "truncated", reason = "byte_limit" }
    end
    local kind = type(value)
    if kind == "nil" then
        return { kind = "nil" }
    elseif kind == "boolean" then
        return { kind = "boolean", value = value }
    elseif kind == "number" then
        if value ~= value then
            return { kind = "number", value = "nan" }
        elseif value == math.huge then
            return { kind = "number", value = "inf" }
        elseif value == -math.huge then
            return { kind = "number", value = "-inf" }
        end
        return { kind = "number", value = value }
    elseif kind == "string" then
        local text = value
        local truncated = false
        if #text > st.max_string then
            text = text:sub(1, st.max_string - 16) .. "...[truncated]"
            truncated = true
        end
        ctx.bytes = ctx.bytes + #text + 16
        if ctx.bytes > st.max_bytes then
            ctx.byte_limit = true
            return { kind = "truncated", reason = "byte_limit" }
        end
        return { kind = "string", value = text, length = #value, truncated = truncated }
    elseif kind == "table" then
        if ctx.active[value] then
            return { kind = "table", cycle = true }
        end
        if ctx.seen[value] then
            return { kind = "table", repeated = true, ref = ctx.seen[value] }
        end
        if depth >= st.max_depth then
            return { kind = "table", truncated = true, reason = "depth_limit" }
        end
        ctx.active[value] = path
        if ctx.seen_count < 256 then
            ctx.seen[value] = path
            ctx.seen_count = ctx.seen_count + 1
        end
        local entries = {}
        local entry_count = 0
        local redacted_fields = 0
        local truncated = false
        local reason = nil
        local key = nil
        while true do
            local next_key, next_value = next(value, key)
            if next_key == nil then
                break
            end
            key = next_key
            if not (type(next_key) == "string" and is_denied_name(next_key)) then
                if entry_count >= st.max_table_entries then
                    truncated = true
                    reason = "entry_limit"
                    break
                end
                if ctx.count + 2 > st.max_values then
                    ctx.value_limit = true
                    truncated = true
                    reason = "value_limit"
                    break
                end
                if ctx.bytes >= st.max_bytes then
                    ctx.byte_limit = true
                    truncated = true
                    reason = "byte_limit"
                    break
                end
                local key_tree = safe_value(st, ctx, next_key, depth + 1, path .. ".k" .. tostring(entry_count))
                local value_tree = safe_value(st, ctx, next_value, depth + 1, path .. ".v" .. tostring(entry_count))
                entry_count = entry_count + 1
                entries[#entries + 1] = { key = key_tree, value = value_tree }
                if ctx.byte_limit or ctx.value_limit then
                    truncated = true
                    reason = reason or (ctx.byte_limit and "byte_limit" or "value_limit")
                    break
                end
            else
                redacted_fields = redacted_fields + 1
            end
        end
        ctx.active[value] = nil
        return {
            kind = "table",
            entries = entries,
            entry_count = entry_count,
            redacted_fields = redacted_fields,
            truncated = truncated,
            reason = reason,
        }
    elseif kind == "function" then
        local info = debug.getinfo(value, "S")
        ctx.bytes = ctx.bytes + 24
        local function_source = info and info.source or nil
        if type(function_source) ~= "string" or function_source:sub(1, 1) ~= "@" then
            function_source = "<chunk>"
        end
        return {
            kind = "function",
            source = function_source,
            linedefined = info and info.linedefined or -1,
            what = info and info.what or "Lua",
        }
    elseif kind == "userdata" then
        ctx.bytes = ctx.bytes + 24
        return { kind = "userdata", metatable_invoked = false }
    elseif kind == "thread" then
        ctx.bytes = ctx.bytes + 16
        return { kind = "thread", metatable_invoked = false }
    else
        ctx.bytes = ctx.bytes + 16
        return { kind = tostring(kind), metatable_invoked = false }
    end
end

local function process_line(st, line)
    if type(line) ~= "number" or line <= 0 then
        return
    end
    -- Inside this helper (hook -> process_line), level 3 is the current
    -- target frame and subsequent levels are its callers.
    local info = debug.getinfo(3, "Sln")
    if not info then
        return
    end
    local source = info.source or "?"
    local path = source_path(st, source)
    if not path then
        return
    end
    local by_line = st.bp_by_path[path]
    if not by_line then
        return
    end
    for _, bp in pairs(st.breakpoints) do
        if bp.active and bp.aliases[path] and not bp.bound then
            bp.bound = true
            bp.state = "bound"
            bp.bound_source = source
        end
    end
    local bp_id = by_line[line]
    if not bp_id then
        return
    end
    local bp = st.breakpoints[bp_id]
    if not bp or not bp.active then
        return
    end
    bp.hit_count = bp.hit_count + 1
    st.stats.hit_seq = (st.stats.hit_seq or 0) + 1
    local hit_id = st.handle_id .. ":hit:" .. tostring(st.stats.hit_seq)
    local ctx = {
        count = 0,
        bytes = 0,
        active = {},
        seen = {},
        seen_count = 0,
        value_limit = false,
        byte_limit = false,
        frame_limit = false,
    }
    local frames = {}
    local frame_index = 0
    local frame_level = 3
    while frame_index < st.max_frames do
        local frame_info = debug.getinfo(frame_level, "Slnf")
        if not frame_info then
            break
        end
        local frame_source = frame_info.source or "?"
        local frame_path, frame_dynamic = source_path(st, frame_source)
        local frame_allowed = frame_path ~= nil
            and (bp.aliases[frame_path] == true or variable_path_allowed(st, frame_path))
        local restricted_reason = nil
        if frame_path == nil then
            restricted_reason = frame_dynamic and "dynamic_or_unknown_source" or "source_unresolved"
        elseif not frame_allowed then
            restricted_reason = "frame_outside_authorized_scope"
        end
        local locals = {}
        local upvalues = {}
        local local_index = 1
        while frame_allowed do
            local lname, lval = debug.getlocal(frame_level, local_index)
            if lname == nil then
                break
            end
            if value_name_allowed(st, bp, lname) then
                if ctx.count >= st.max_values then
                    ctx.value_limit = true
                elseif ctx.bytes >= st.max_bytes then
                    ctx.byte_limit = true
                else
                    local item = {
                        name = lname,
                        value = safe_value(st, ctx, lval, 1, hit_id .. ".f" .. frame_index .. ".local." .. lname),
                    }
                    locals[#locals + 1] = item
                end
            end
            local_index = local_index + 1
            if local_index > 512 then
                break
            end
        end
        if frame_allowed and frame_info.func then
            local upvalue_index = 1
            while true do
                local uname, uval = debug.getupvalue(frame_info.func, upvalue_index)
                if uname == nil then
                    break
                end
                if value_name_allowed(st, bp, uname) then
                    if ctx.count >= st.max_values then
                        ctx.value_limit = true
                    elseif ctx.bytes >= st.max_bytes then
                        ctx.byte_limit = true
                    else
                        local item = {
                            name = uname,
                            value = safe_value(st, ctx, uval, 1, hit_id .. ".f" .. frame_index .. ".up." .. uname),
                        }
                        upvalues[#upvalues + 1] = item
                    end
                end
                upvalue_index = upvalue_index + 1
                if upvalue_index > 512 then
                    break
                end
            end
        end
        local safe_source = frame_path and ("@" .. frame_path) or (frame_info.what == "C" and "=[C]" or "<chunk>")
        frames[#frames + 1] = {
            frame_id = hit_id .. ":frame:" .. tostring(frame_index),
            index = frame_index,
            name = frame_info.name or "unknown",
            namewhat = frame_info.namewhat or "",
            what = frame_info.what or "Lua",
            source = safe_source,
            file = frame_path or vim.NIL,
            linedefined = frame_info.linedefined or -1,
            currentline = frame_info.currentline and frame_info.currentline > 0 and frame_info.currentline or line,
            restricted_reason = restricted_reason,
            scopes = {
                locals = {
                    name = "locals",
                    scope_id = hit_id .. ":frame:" .. tostring(frame_index) .. ":locals",
                    items = locals,
                    count = #locals,
                },
                upvalues = {
                    name = "upvalues",
                    scope_id = hit_id .. ":frame:" .. tostring(frame_index) .. ":upvalues",
                    items = upvalues,
                    count = #upvalues,
                },
            },
        }
        frame_index = frame_index + 1
        frame_level = frame_level + 1
    end
    if debug.getinfo(frame_level, "S") then
        ctx.frame_limit = true
    end
    local reasons = {}
    if ctx.frame_limit then
        reasons[#reasons + 1] = "frame_limit"
    end
    if ctx.value_limit then
        reasons[#reasons + 1] = "value_limit"
    end
    if ctx.byte_limit then
        reasons[#reasons + 1] = "byte_limit"
    end
    local snapshot = {
        hit_id = hit_id,
        breakpoint_id = bp.id,
        source = source,
        file = path,
        line = line,
        hit_count = bp.hit_count,
        max_hits = bp.max_hits,
        captured_at_ms = now_ms(),
        frames = frames,
        frame_count = #frames,
        value_count = ctx.count,
        approximate_bytes = ctx.bytes,
        truncated = #reasons > 0,
        reasons = reasons,
        limits = {
            max_frames = st.max_frames,
            max_depth = st.max_depth,
            max_values = st.max_values,
            max_bytes = st.max_bytes,
            max_string = st.max_string,
            max_table_entries = st.max_table_entries,
        },
    }
    st.hits[hit_id] = snapshot
    st.hit_order[#st.hit_order + 1] = hit_id
    while #st.hit_order > MAX_BREAKPOINT_HITS do
        local oldest = table.remove(st.hit_order, 1)
        if oldest then
            st.hits[oldest] = nil
            st.evicted_hits[oldest] = true
            st.evicted_order[#st.evicted_order + 1] = oldest
            st.stats.hits_evicted = (st.stats.hits_evicted or 0) + 1
            while #st.evicted_order > MAX_EVICTED_HISTORY do
                local old_evicted = table.remove(st.evicted_order, 1)
                if old_evicted then
                    st.evicted_hits[old_evicted] = nil
                end
            end
        end
    end
    st.stats.hits_emitted = (st.stats.hits_emitted or 0) + 1
    if bp.hit_count >= bp.max_hits then
        bp.active = false
        bp.state = "completed"
        for alias, line_map in pairs(st.bp_line_maps) do
            if line_map[line] == bp.id then
                line_map[line] = nil
            end
        end
        st.has_breakpoints = false
        for _, other in pairs(st.breakpoints) do
            if other.active then
                st.has_breakpoints = true
                break
            end
        end
    end
    if type(st.emit) == "function" then
        local ok, err = pcall(st.emit, {
            type = "hit",
            channel = "breakpoints",
            hit_id = hit_id,
            breakpoint_id = bp.id,
            file = path,
            line = line,
            hit_count = bp.hit_count,
            max_hits = bp.max_hits,
            frame_count = #frames,
            value_count = ctx.count,
            truncated = #reasons > 0,
            reasons = reasons,
        })
        if not ok then
            st.stats.faults = st.stats.faults + 1
            st.last_fault = tostring(err)
        end
    end
end

local function frame_payload(frame, extra)
    local payload = {
        channel = "calls",
        correlation_id = frame.id,
        parent_id = frame.parent_id or vim.NIL,
        function_name = frame.name or "unknown",
        namewhat = frame.namewhat or "",
        what = frame.what or "Lua",
        source = frame.source,
        file = frame.path or vim.NIL,
        linedefined = frame.linedefined,
        line = frame.line or frame.linedefined,
        depth = frame.depth,
        thread = frame.thread,
    }
    if frame.name_unreliable then
        payload.name_unreliable = true
    end
    if frame.reported_name then
        payload.reported_name = frame.reported_name
    end
    if extra then
        for key, value in pairs(extra) do
            payload[key] = value
        end
    end
    return payload
end

local function emit_incomplete(st, frame, reason)
    if type(st.emit) ~= "function" then
        return
    end
    st.stats.incomplete = st.stats.incomplete + 1
    local payload = frame_payload(frame, {
        type = "call_incomplete",
        reason = reason,
        duration_ms = vim.NIL,
    })
    local ok, err = pcall(st.emit, payload)
    if not ok then
        st.stats.faults = st.stats.faults + 1
        st.last_fault = tostring(err)
    end
end

-- Pop frames that were unwound without a return event, or replaced by a tail
-- call. Returns the last popped frame, if any. No duration is synthesized.
local function reconcile_thread(st, thread, parent)
    local popped_last = nil
    while #thread.frames > 0 do
        local top = thread.frames[#thread.frames]
        if parent and parent.source == top.source and (parent.linedefined or -1) == top.linedefined then
            break
        end
        thread.frames[#thread.frames] = nil
        if parent == nil and top.depth > 1 then
            -- Keep walking: a tail call or exception may have removed several
            -- instrumented frames while an untraced frame called us.
        end
        popped_last = top
        emit_incomplete(st, top, "missing_return_or_tail_call")
    end
    if popped_last then
        st.stats.tail_calls = st.stats.tail_calls + 1
    end
    return popped_last
end

local function handle_event(st, event, line, info)
    local emit = st.emit
    if type(emit) ~= "function" then
        return
    end
    if event ~= "call" and event ~= "return" and event ~= "tail call" then
        return
    end
    local co = coroutine.running()
    local key = co or st.main_key
    local thread = st.threads[key]
    if not thread then
        thread = { frames = {} }
        st.threads[key] = thread
        if co then
            st.stats.coroutine_threads = st.stats.coroutine_threads + 1
        end
    end
    local source = info.source or "?"
    local path, dynamic = source_path(st, source)
    local traced = is_traced(st, path)
    if event == "call" or event == "tail call" then
        local parent = debug.getinfo(4, "Sl")
        local replaced = nil
        if #thread.frames > 0 then
            replaced = reconcile_thread(st, thread, parent)
        end
        if not traced then
            if dynamic and info.what ~= "C" then
                st.stats.dynamic_sources = st.stats.dynamic_sources + 1
            end
            return
        end
        st.stats.events = st.stats.events + 1
        st.stats.next_id = st.stats.next_id + 1
        local parent_frame = thread.frames[#thread.frames]
        local name = info.name or "unknown"
        local name_reliable = true
        if replaced and replaced.name == info.name and replaced.linedefined ~= (info.linedefined or -1) then
            -- LuaJIT reports the tail caller's name on the replacement frame.
            name = "unknown"
            name_reliable = false
        end
        local frame = {
            id = st.handle_id .. ":call:" .. tostring(st.stats.next_id),
            source = source,
            path = path,
            linedefined = info.linedefined or -1,
            line = (info.currentline and info.currentline > 0) and info.currentline or (info.linedefined or -1),
            name = name,
            reported_name = info.name,
            namewhat = info.namewhat or "",
            what = info.what or "Lua",
            depth = #thread.frames + 1,
            started_ms = now_ms(),
            parent_id = parent_frame and parent_frame.id or nil,
            thread = co and "coroutine" or "main",
            name_unreliable = not name_reliable,
        }
        thread.frames[#thread.frames + 1] = frame
        st.stats.calls = st.stats.calls + 1
        local ok, err = pcall(emit, frame_payload(frame, { type = "call_enter" }))
        if not ok then
            st.stats.faults = st.stats.faults + 1
            st.last_fault = tostring(err)
        end
        return
    end
    if event == "return" then
        if not traced or #thread.frames == 0 then
            return
        end
        local top = thread.frames[#thread.frames]
        if top.source ~= source or top.linedefined ~= (info.linedefined or -1) then
            return
        end
        thread.frames[#thread.frames] = nil
        local elapsed = now_ms() - (top.started_ms or now_ms())
        if elapsed < 0 then
            elapsed = 0
        end
        local return_line = info.currentline
        if not return_line or return_line <= 0 then
            return_line = line
        end
        st.stats.events = st.stats.events + 1
        st.stats.returns = st.stats.returns + 1
        local payload = frame_payload(top, {
            type = "call_return",
            line = return_line and return_line > 0 and return_line or top.line,
            duration_ms = elapsed,
        })
        local ok, err = pcall(emit, payload)
        if not ok then
            st.stats.faults = st.stats.faults + 1
            st.last_fault = tostring(err)
        end
    end
end

local function new_hook(_st)
    return function(event, line)
        local st = active_state
        if not st or not st.active or st.suspended then
            return
        end
        if event == "line" then
            if st.variables_enabled and st.has_breakpoints then
                process_line(st, line)
            end
            return
        end
        if event ~= "call" and event ~= "return" and event ~= "tail call" then
            return
        end
        -- Direct getinfo(2) is the called or returning function. Skip C calls
        -- immediately: the hook fires for every C library/Neovim API call and
        -- they have no traceable Lua source.
        local info = debug.getinfo(2, "Sln")
        if not info or info.what == "C" then
            return
        end
        if not st.calls_enabled then
            return
        end
        handle_event(st, event, line, info)
    end
end

local function check_hook_state(st)
    if not st.active then
        return st.stop_hook_state or "removed"
    end
    if st.suspended then
        return "owned"
    end
    local current = debug.gethook()
    if current == st.hook_func then
        return "owned"
    end
    if current == nil then
        st.stats.hook_removed = true
        return "removed"
    end
    st.stats.hook_replaced = true
    return "replaced"
end

local function describe_state(st)
    local hook_state = check_hook_state(st)
    local unclosed = 0
    for _, thread in pairs(st.threads) do
        unclosed = unclosed + #thread.frames
    end
    return {
        installed = true,
        active = st.active,
        handle_id = st.handle_id,
        protocol = 1,
        mask = st.mask,
        hook_state = hook_state,
        hook_replaced = st.stats.hook_replaced == true or hook_state == "replaced",
        hook_removed = st.stats.hook_removed == true or hook_state == "removed",
        preserved_replacement = st.preserved_replacement == true,
        flushed_jit = st.flushed_jit == true,
        calls_enabled = st.calls_enabled == true,
        variables_enabled = st.variables_enabled == true,
        filters = {
            exact_count = st.exact_count,
            roots = st.root_count,
            variable_names = st.allow_name_count or 0,
        },
        stats = {
            events = st.stats.events,
            calls = st.stats.calls,
            returns = st.stats.returns,
            incomplete = st.stats.incomplete,
            tail_calls = st.stats.tail_calls,
            dynamic_sources = st.stats.dynamic_sources,
            coroutine_threads = st.stats.coroutine_threads,
            unclosed_frames = unclosed,
            faults = st.stats.faults,
            last_fault = st.stats.last_fault,
            breakpoints = (function()
                local count = 0
                local active = 0
                local bound = 0
                for _, bp in pairs(st.breakpoints or {}) do
                    count = count + 1
                    if bp.active then
                        active = active + 1
                    end
                    if bp.bound then
                        bound = bound + 1
                    end
                end
                return { total = count, active = active, bound = bound }
            end)(),
            hits_emitted = st.stats.hits_emitted or 0,
            hits_retained = st.hit_order and #st.hit_order or 0,
            hits_evicted = st.stats.hits_evicted or 0,
        },
        limits = {
            traced_files = "only Lua functions whose @source path matches the configured files or roots are recorded",
            dynamic_sources = "chunks loaded from strings (no @path source) have no file identity and are not traced",
            tail_calls = "tail calls replace the caller frame; missing returns become call_incomplete without duration",
            coroutines = "the hook is inherited by new coroutines and depth is tracked per thread; incomplete returns remain unverified",
            jit = "compiled LuaJIT traces are flushed at installation so call/return hooks remain observable; this adds warm-up cost",
            preexisting_hook = "an existing Lua debug hook is never replaced; installation fails with hook_conflict",
            snapshots = "each hit copies at most 16 frames, 3 value levels, 128 values, 32 KiB and 256-byte strings without invoking metamethods; only 16 hits are retained and older hit ids return hit_evicted",
        },
    }
end

function M.available()
    return type(debug) == "table"
        and type(debug.sethook) == "function"
        and type(debug.gethook) == "function"
        and type(debug.getinfo) == "function"
        and type(coroutine) == "table"
        and type(coroutine.running) == "function"
end

function M.start(handle_id, opts)
    if not M.available() then
        return {
            error = {
                code = "unsupported_capability",
                message = "Lua debug hook is unavailable in this target",
            },
        }
    end
    if type(handle_id) ~= "string" or handle_id == "" then
        return { error = { code = "invalid_params", message = "handle_id is required" } }
    end
    if active_state and active_state.active then
        return {
            error = {
                code = "hook_conflict",
                message = "another capture already owns the Lua debug hook",
            },
        }
    end
    local existing, mask, count = debug.gethook()
    if existing ~= nil then
        return {
            error = {
                code = "hook_conflict",
                message = "an existing Lua debug hook is active; it was left untouched",
                existing_mask = tostring(mask or ""),
                existing_count = tonumber(count) or 0,
            },
        }
    end
    if type(opts) ~= "table" or type(opts.emit) ~= "function" then
        return {
            error = {
                code = "invalid_params",
                message = "calls runtime requires an emit callback",
            },
        }
    end
    local cwd = type(opts.cwd) == "string" and opts.cwd ~= "" and opts.cwd or vim.fn.getcwd()
    local calls_enabled = opts.calls
    if calls_enabled == nil then
        calls_enabled = true
    end
    local variables_enabled = opts.variables == true
    if not calls_enabled and not variables_enabled then
        return {
            error = {
                code = "invalid_params",
                message = "runtime requires at least one of calls or variables capture",
            },
        }
    end
    local filters = compile_filters(opts.filters, cwd)
    if calls_enabled and filters.exact_count == 0 and filters.root_count == 0 then
        return {
            error = {
                code = "invalid_params",
                message = "calls capture requires filters.calls.files or filters.calls.roots",
            },
        }
    end
    local variable_names = parse_variable_names(opts.filters)
    local allow_names = {}
    for _, name in ipairs(variable_names) do
        if not is_denied_name(name) then
            allow_names[name] = true
        end
    end
    local allow_name_count = 0
    for _ in pairs(allow_names) do
        allow_name_count = allow_name_count + 1
    end
    if variables_enabled and allow_name_count == 0 then
        return {
            error = {
                code = "invalid_params",
                message = "variables capture requires filters.variables.names with at least one allowed variable name",
            },
        }
    end
    local st = {
        handle_id = handle_id,
        active = true,
        emit = opts.emit,
        gap = opts.gap,
        cwd = cwd,
        exact = filters.exact,
        roots = filters.roots,
        var_exact = filters.var_exact,
        var_roots = filters.var_roots,
        exact_count = filters.exact_count,
        root_count = filters.root_count,
        path_cache = filters.path_cache,
        threads = setmetatable({}, { __mode = "k" }),
        main_key = {},
        stats = {
            events = 0,
            calls = 0,
            returns = 0,
            incomplete = 0,
            tail_calls = 0,
            dynamic_sources = 0,
            coroutine_threads = 0,
            faults = 0,
            next_id = 0,
        },
        calls_enabled = calls_enabled,
        variables_enabled = variables_enabled,
        allow_names = allow_names,
        allow_name_count = allow_name_count,
        breakpoints = {},
        bp_by_path = {},
        bp_line_maps = {},
        has_breakpoints = false,
        hits = {},
        hit_order = {},
        evicted_hits = {},
        evicted_order = {},
        max_frames = 16,
        max_depth = 3,
        max_values = 128,
        max_bytes = 32 * 1024,
        max_string = 256,
        max_table_entries = 16,
        mask = (calls_enabled and "cr" or "") .. (variables_enabled and "l" or ""),
        flushed_jit = false,
        preserved_replacement = false,
    }
    st.hook_func = new_hook(st)
    if jit and type(jit.flush) == "function" then
        local ok = pcall(jit.flush)
        st.flushed_jit = ok
    end
    local ok, err = pcall(debug.sethook, st.hook_func, st.mask, 0)
    if not ok then
        return {
            error = {
                code = "collector_install_failed",
                message = "Lua debug hook installation failed: " .. tostring(err),
            },
        }
    end
    active_state = st
    return {
        installed = true,
        handle_id = handle_id,
        mask = st.mask,
        flushed_jit = st.flushed_jit,
        filters = { exact_count = st.exact_count, roots = st.root_count },
        coverage = describe_state(st),
    }
end

-- Temporarily detach only our own hook while the recorder serializes its
-- internal queue (no user code runs on this single-threaded Lua state). This
-- avoids tracing the collector's own bookkeeping calls and keeps pulls fast.
function M.suspend(handle_id)
    local st = active_state
    if not st or not st.active or st.handle_id ~= handle_id or st.suspended then
        return { suspended = false }
    end
    if debug.gethook() == st.hook_func then
        debug.sethook()
        st.suspended = true
        st.suspend_removed = true
        return { suspended = true }
    end
    return { suspended = false }
end

function M.resume(handle_id)
    local st = active_state
    if not st or not st.active or st.handle_id ~= handle_id or not st.suspended then
        return { resumed = false }
    end
    st.suspended = false
    if st.suspend_removed then
        st.suspend_removed = false
        local current = debug.gethook()
        if current == nil then
            debug.sethook(st.hook_func, st.mask, 0)
            return { resumed = true }
        end
        st.stats.hook_replaced = true
        return { resumed = false, hook_state = "replaced" }
    end
    return { resumed = true }
end

local function require_active(handle_id)
    local st = active_state
    if not st or not st.active or st.handle_id ~= handle_id then
        return nil,
            {
                error = {
                    code = "not_reserved",
                    message = "no active runtime capture owns this handle",
                },
            }
    end
    return st, nil
end

function M.breakpoint_set(handle_id, opts)
    local st, err = require_active(handle_id)
    if not st then
        return err
    end
    if not st.variables_enabled then
        return {
            error = {
                code = "scope_denied",
                message = "variables capture scope was not granted for this session",
            },
        }
    end
    if check_hook_state(st) ~= "owned" then
        return {
            error = {
                code = "hook_conflict",
                message = "the Lua debug hook is no longer owned by this capture",
                hook_state = check_hook_state(st),
            },
        }
    end
    if type(opts) ~= "table" then
        return { error = { code = "invalid_params", message = "breakpoint options are required" } }
    end
    local breakpoint_id = opts.breakpoint_id
    if type(breakpoint_id) ~= "string" or breakpoint_id == "" then
        return { error = { code = "invalid_params", message = "breakpoint_id is required" } }
    end
    local line = tonumber(opts.line)
    if not line or line <= 0 or line ~= math.floor(line) then
        return { error = { code = "invalid_params", message = "line must be a positive integer" } }
    end
    local path = normalize_abs(opts.file, st.cwd)
    if not path then
        return { error = { code = "invalid_params", message = "file path is required" } }
    end
    local max_hits = math.max(1, math.min(5, tonumber(opts.max_hits) or 1))
    -- Aliases are precomputed and authorized by the server against the real
    -- approved paths. The hook never expands directory prefixes or resolves
    -- symlinks itself.
    local aliases = {}
    if type(opts.aliases) == "table" then
        for _, alias in ipairs(opts.aliases) do
            if type(alias) == "string" and alias ~= "" then
                local normalized = normalize_abs(alias, st.cwd)
                if normalized then
                    aliases[normalized] = true
                end
            end
        end
    end
    aliases[path] = true
    -- Ensure the hook observes line events and flushes JIT traces once if the
    -- earlier mode did not include line hooks.
    if not st.mask:find("l", 1, true) then
        local current = debug.gethook()
        if current ~= st.hook_func then
            return {
                error = {
                    code = "hook_conflict",
                    message = "the Lua debug hook is no longer owned by this capture",
                },
            }
        end
        st.mask = st.mask .. "l"
        debug.sethook(st.hook_func, st.mask, 0)
        if jit and type(jit.flush) == "function" then
            st.flushed_jit = pcall(jit.flush) and true or st.flushed_jit
        end
    end
    local names = {}
    local names_count = 0
    if type(opts.names) == "table" then
        for _, name in ipairs(opts.names) do
            if type(name) == "string" and name ~= "" and not names[name] then
                names[name] = true
                names_count = names_count + 1
            end
        end
    end
    local bp = {
        id = breakpoint_id,
        file = path,
        line = line,
        max_hits = max_hits,
        names = names,
        names_count = names_count,
        aliases = aliases,
        bound = false,
        state = "pending",
        active = true,
        hit_count = 0,
        created_at_ms = now_ms(),
    }
    st.breakpoints[breakpoint_id] = bp
    for alias, _ in pairs(aliases) do
        local line_map = st.bp_line_maps[alias]
        if not line_map then
            line_map = {}
            st.bp_line_maps[alias] = line_map
            st.bp_by_path[alias] = line_map
        end
        line_map[line] = breakpoint_id
    end
    st.has_breakpoints = true
    return {
        breakpoint_id = breakpoint_id,
        state = bp.state,
        file = bp.file,
        line = bp.line,
        max_hits = bp.max_hits,
        names_count = bp.names_count,
        hit_count = 0,
        mask = st.mask,
        hook_state = "owned",
    }
end

function M.breakpoint_list(handle_id)
    local st, err = require_active(handle_id)
    if not st then
        return err
    end
    local list = {}
    for _, bp in pairs(st.breakpoints) do
        list[#list + 1] = {
            breakpoint_id = bp.id,
            file = bp.file,
            line = bp.line,
            state = bp.active and (bp.bound and "bound" or "pending") or (bp.state or "completed"),
            bound = bp.bound == true,
            active = bp.active == true,
            hit_count = bp.hit_count,
            max_hits = bp.max_hits,
            names_count = bp.names_count,
            created_at_ms = bp.created_at_ms,
        }
    end
    table.sort(list, function(a, b)
        return tostring(a.breakpoint_id) < tostring(b.breakpoint_id)
    end)
    return {
        breakpoints = list,
        hits_retained = #st.hit_order,
        hits_evicted = st.stats.hits_evicted or 0,
        max_hits_retained = MAX_BREAKPOINT_HITS,
        hook_state = check_hook_state(st),
    }
end

function M.breakpoint_remove(handle_id, breakpoint_id)
    local st, err = require_active(handle_id)
    if not st then
        return err
    end
    local bp = st.breakpoints[breakpoint_id]
    if not bp then
        return { removed = false, breakpoint_id = breakpoint_id }
    end
    st.breakpoints[breakpoint_id] = nil
    for alias, line_map in pairs(st.bp_line_maps) do
        if line_map[bp.line] == breakpoint_id then
            line_map[bp.line] = nil
        end
    end
    st.has_breakpoints = false
    for _, other in pairs(st.breakpoints) do
        if other.active then
            st.has_breakpoints = true
            break
        end
    end
    return { removed = true, breakpoint_id = breakpoint_id }
end

function M.breakpoint_clear(handle_id)
    local st, err = require_active(handle_id)
    if not st then
        return err
    end
    local ids = {}
    local cleared = 0
    for id, _ in pairs(st.breakpoints) do
        ids[#ids + 1] = id
        cleared = cleared + 1
    end
    table.sort(ids)
    st.breakpoints = {}
    st.bp_by_path = {}
    st.bp_line_maps = {}
    st.has_breakpoints = false
    return { cleared = cleared, breakpoint_ids = ids }
end

function M.hit_get(handle_id, hit_id)
    local st, err = require_active(handle_id)
    if not st then
        return err
    end
    if type(hit_id) ~= "string" or hit_id == "" then
        return { error = { code = "invalid_params", message = "hit_id is required" } }
    end
    local hit = st.hits[hit_id]
    if hit then
        return { hit = hit }
    end
    if st.evicted_hits[hit_id] then
        return {
            error = {
                code = "hit_evicted",
                message = "this hit was evicted by the bounded hit store",
                hit_id = hit_id,
                max_hits_retained = MAX_BREAKPOINT_HITS,
            },
        }
    end
    return {
        error = {
            code = "invalid_hit",
            message = "unknown hit id for this capture",
            hit_id = hit_id,
        },
    }
end

function M.hit_dump(handle_id)
    local st, err = require_active(handle_id)
    if not st then
        return err
    end
    local evicted = {}
    for id, _ in pairs(st.evicted_hits) do
        evicted[#evicted + 1] = id
    end
    table.sort(evicted)
    return {
        hits = st.hits,
        hit_order = st.hit_order,
        evicted = evicted,
        max_hits_retained = MAX_BREAKPOINT_HITS,
    }
end

function M.describe(handle_id)
    if handle_id == nil then
        if active_state then
            return describe_state(active_state)
        end
        return { installed = false, hook_state = "absent" }
    end
    if active_state and active_state.handle_id == handle_id then
        return describe_state(active_state)
    end
    local stopped = stop_history[handle_id]
    if stopped then
        return vim.deepcopy(stopped)
    end
    return { installed = false, hook_state = "absent" }
end

function M.stop(handle_id)
    if active_state and active_state.handle_id == handle_id then
        local st = active_state
        for _, thread in pairs(st.threads) do
            while #thread.frames > 0 do
                local frame = thread.frames[#thread.frames]
                thread.frames[#thread.frames] = nil
                emit_incomplete(st, frame, "unclosed_at_stop")
            end
        end
        local current = debug.gethook()
        local hook_state
        local removed = false
        local preserved = false
        if current == st.hook_func then
            debug.sethook()
            hook_state = "removed"
            removed = true
        elseif current == nil then
            hook_state = "removed"
            removed = true
            st.stats.hook_removed = true
        else
            hook_state = "replaced"
            preserved = true
            st.stats.hook_replaced = true
        end
        st.active = false
        st.stop_hook_state = hook_state
        st.preserved_replacement = preserved
        local result = describe_state(st)
        result.stopped = true
        result.removed = removed
        result.hook_state = hook_state
        result.preserved_replacement = preserved
        result.stats.unclosed_frames = 0
        stop_history[handle_id] = result
        stop_order[#stop_order + 1] = handle_id
        while #stop_order > MAX_STOP_HISTORY do
            local oldest = table.remove(stop_order, 1)
            if oldest then
                stop_history[oldest] = nil
            end
        end
        return result
    end
    local stopped = stop_history[handle_id]
    if stopped then
        return vim.deepcopy(stopped)
    end
    return { stopped = true, installed = false, hook_state = "absent" }
end

function M.reset_for_tests()
    if active_state and active_state.active and debug.gethook() == active_state.hook_func then
        pcall(debug.sethook)
    end
    active_state = nil
    stop_history = {}
    stop_order = {}
end

return M
