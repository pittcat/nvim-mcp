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

local function compile_filters(filters, cwd)
    local st = {
        cwd = cwd,
        exact = {},
        roots = {},
        path_cache = {},
    }
    local call_filters = filters
    if type(filters) == "table" and type(filters.calls) == "table" then
        call_filters = filters.calls
    elseif type(filters) == "table" and type(filters.calls) == "table" then
        call_filters = filters.calls
    end
    local files = {}
    local roots = {}
    if type(call_filters) == "table" then
        if type(call_filters.files) == "table" then
            files = call_filters.files
        elseif type(call_filters.include) == "table" then
            files = call_filters.include
        end
        if type(call_filters.roots) == "table" then
            roots = call_filters.roots
        elseif type(call_filters.include_roots) == "table" then
            roots = call_filters.include_roots
        end
    end
    if #files == 0 and #roots == 0 then
        -- Accept a bare array from `filters.calls = { "a.lua", "b.lua" }`.
        if type(call_filters) == "table" then
            for _, value in ipairs(call_filters) do
                if type(value) == "string" then
                    files[#files + 1] = value
                end
            end
        end
    end
    for _, file in ipairs(files) do
        add_path(st, file, false)
    end
    for _, root in ipairs(roots) do
        add_path(st, root, true)
    end
    local exact_count = 0
    for _ in pairs(st.exact) do
        exact_count = exact_count + 1
    end
    st.exact_count = exact_count
    st.root_count = #st.roots
    return st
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
        filters = { exact_count = st.exact_count, roots = st.root_count },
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
        },
        limits = {
            traced_files = "only Lua functions whose @source path matches the configured files or roots are recorded",
            dynamic_sources = "chunks loaded from strings (no @path source) have no file identity and are not traced",
            tail_calls = "tail calls replace the caller frame; missing returns become call_incomplete without duration",
            coroutines = "the hook is inherited by new coroutines and depth is tracked per thread; incomplete returns remain unverified",
            jit = "compiled LuaJIT traces are flushed at installation so call/return hooks remain observable; this adds warm-up cost",
            preexisting_hook = "an existing Lua debug hook is never replaced; installation fails with hook_conflict",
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
    local filters = compile_filters(opts.filters, cwd)
    if filters.exact_count == 0 and filters.root_count == 0 then
        return {
            error = {
                code = "invalid_params",
                message = "calls capture requires filters.calls.files or filters.calls.roots",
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
        mask = "cr",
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
