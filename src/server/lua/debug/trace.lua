-- Time-limited autocommand observer. It records events that actually fired;
-- it never infers how often a registered callback ran.
local params = vim.json.decode(...)
local warnings = {}

local DEFAULT_EVENTS = {
    "BufReadPost",
    "BufWritePre",
    "BufWritePost",
    "FileType",
    "LspAttach",
    "User",
    "CursorMoved",
    "InsertEnter",
    "InsertLeave",
}
local MAX_EVENTS = 64
local MAX_DATA_BYTES = 1024
-- How long a stopped trace stays readable before it is finally released.
local FROZEN_RETENTION_MS = 60000

local function opt(value)
    if value == nil or value == vim.NIL then
        return nil
    end
    return value
end

local function fail(code, message)
    return { error = { code = code, message = message } }
end

local store = rawget(_G, "__nvim_mcp_debug_traces")
if type(store) ~= "table" then
    store = {}
    _G.__nvim_mcp_debug_traces = store
end

local function close_timer(timer)
    if timer then
        timer:stop()
        timer:close()
    end
end

local function release_listeners(trace)
    close_timer(trace.timer)
    trace.timer = nil
    pcall(vim.api.nvim_del_augroup_by_id, trace.group)
end

local function drop(trace)
    release_listeners(trace)
    close_timer(trace.retain_timer)
    trace.retain_timer = nil
    if store[trace.id] == trace then
        store[trace.id] = nil
    end
end

local function start(request)
    local id = opt(request.id)
    if type(id) ~= "string" or id == "" then
        return fail("invalid_params", "id is required")
    end
    local events = opt(request.events)
    if type(events) ~= "table" or #events == 0 then
        events = DEFAULT_EVENTS
    end
    if #events > MAX_EVENTS then
        return fail("invalid_params", ("at most %d events may be observed"):format(MAX_EVENTS))
    end
    for _, event in ipairs(events) do
        if type(event) ~= "string" or event == "" then
            return fail("invalid_params", "event names must be non-empty strings")
        end
    end
    local duration = math.min(math.max(tonumber(opt(request.duration_ms)) or 30000, 1000), 120000)
    local capacity = math.min(math.max(tonumber(opt(request.capacity)) or 500, 1), 2000)
    local retention_ms = math.min(math.max(tonumber(opt(request.retention_ms)) or FROZEN_RETENTION_MS, 1000), 120000)
    local buffer = opt(request.buffer)
    if buffer ~= nil then
        buffer = math.floor(buffer)
    end
    local user_pattern = opt(request.user_pattern)

    if store[id] then
        drop(store[id])
    end

    local group_name = "nvim_mcp_debug_trace_" .. id
    local group = vim.api.nvim_create_augroup(group_name, { clear = true })
    local trace = {
        id = id,
        group = group,
        events = {},
        capacity = capacity,
        seq = 0,
        dropped = 0,
        stopped = false,
        started = vim.uv.hrtime(),
        duration_ms = duration,
        retention_ms = retention_ms,
        observed = {},
    }

    local function record(event, args)
        if trace.stopped then
            return
        end
        if buffer and args.buf ~= buffer then
            return
        end
        if event == "User" and user_pattern and args.match ~= user_pattern then
            return
        end
        trace.seq = trace.seq + 1
        local entry = {
            seq = trace.seq,
            event = event,
            time_ms = (vim.uv.hrtime() - trace.started) / 1e6,
            buffer = args.buf,
            match = args.match,
            source = "observed",
            basis = "autocommand observer",
        }
        if args.data ~= nil then
            local ok, text = pcall(vim.inspect, args.data)
            if not ok then
                text = "<uninspectable>"
            end
            text = tostring(text)
            if #text > MAX_DATA_BYTES then
                local chars = math.max(1, math.floor(MAX_DATA_BYTES / 2))
                text = vim.fn.strcharpart(text, 0, chars) .. "…[truncated]"
            end
            entry.data = text
        end
        table.insert(trace.events, entry)
        while #trace.events > trace.capacity do
            table.remove(trace.events, 1)
            trace.dropped = trace.dropped + 1
        end
    end

    for _, event in ipairs(events) do
        local ok, err = pcall(vim.api.nvim_create_autocmd, event, {
            group = group,
            pattern = "*",
            callback = function(args)
                record(event, args)
            end,
        })
        if not ok then
            pcall(vim.api.nvim_del_augroup_by_id, group)
            return fail("invalid_params", "unknown or invalid event: " .. tostring(event) .. " (" .. tostring(err) .. ")")
        end
        table.insert(trace.observed, event)
    end

    trace.timer = vim.uv.new_timer()
    trace.timer:start(
        duration,
        0,
        vim.schedule_wrap(function()
            -- The trace expires on its own, so an interrupted RPC leaves no
            -- listener and no data behind.
            if store[trace.id] == trace then
                drop(trace)
            end
        end)
    )
    store[id] = trace

    return {
        data = {
            id = id,
            events = trace.observed,
            duration_ms = duration,
            capacity = capacity,
            group = group_name,
            source = "observed",
            basis = "observer group created in the target instance",
        },
        warnings = warnings,
    }
end

local function get(request)
    local id = opt(request.id)
    local trace = store[id]
    if not trace then
        return { data = { id = id, known = false, events = {}, retained = false }, warnings = warnings }
    end
    local after = tonumber(opt(request.after)) or 0
    local events = {}
    for _, entry in ipairs(trace.events) do
        if entry.seq > after then
            table.insert(events, entry)
        end
    end
    return {
        data = {
            id = id,
            known = true,
            retained = true,
            state = trace.stopped and "stopped" or "active",
            events = events,
            total_seen = trace.seq,
            dropped = trace.dropped,
            first_seq = trace.events[1] and trace.events[1].seq or vim.NIL,
            elapsed_ms = (vim.uv.hrtime() - trace.started) / 1e6,
            source = "observed",
            basis = "events recorded by the observer",
        },
        warnings = warnings,
    }
end

local function stop(request)
    local id = opt(request.id)
    local trace = store[id]
    if not trace then
        return { data = { id = id, known = false, stopped = false }, warnings = warnings }
    end
    trace.stopped = true
    release_listeners(trace)
    -- Frozen records have their own retention timer, independent of the
    -- listener lifetime, so they are released even if nobody clears them.
    close_timer(trace.retain_timer)
    local retain = vim.uv.new_timer()
    if retain then
        retain:start(
            trace.retention_ms,
            0,
            vim.schedule_wrap(function()
                if store[trace.id] == trace then
                    drop(trace)
                end
            end)
        )
        trace.retain_timer = retain
    end
    return {
        data = {
            id = id,
            known = true,
            stopped = true,
            retained = true,
            retention_ms = trace.retention_ms,
            total_seen = trace.seq,
            dropped = trace.dropped,
            source = "observed",
            basis = "observer removed; the recorded page is frozen until its retention timer expires",
        },
        warnings = warnings,
    }
end

local function clear(request)
    local id = opt(request.id)
    local trace = store[id]
    if trace then
        drop(trace)
    end
    return { data = { id = id, cleared = true, known = trace ~= nil }, warnings = warnings }
end

local op = opt(params.op) or "get"
if op == "start" then
    return start(params)
elseif op == "get" then
    return get(params)
elseif op == "stop" then
    return stop(params)
elseif op == "clear" then
    return clear(params)
end
return fail("invalid_params", "unknown op: " .. tostring(op))
