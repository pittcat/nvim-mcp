-- Loaded with --cmd before the configuration of an experiment instance, so
-- Lua autocmd registration can be timed without changing what the
-- configuration does (KTD6). A live instance is never instrumented.
local state = {
    wrapped = false,
    conflict = false,
    skipped_reason = nil,
    callbacks = {},
    sampler = { available = false, started = false, error = nil, samples = {} },
}
_G.__nvim_mcp_debug_profile = state

local function pack(...)
    local values = { ... }
    values.n = select("#", ...)
    return values
end

-- Lua 5.1 has a global unpack; later versions moved it to table.unpack.
local unpack_values = table.unpack or unpack

local measures = {}
for measure in string.gmatch(vim.env.NVIM_MCP_DEBUG_PROFILE or "", "[^,]+") do
    measures[measure] = true
end

if measures.callbacks then
    local original = vim.api.nvim_create_autocmd
    if type(original) ~= "function" then
        state.skipped_reason = "vim.api.nvim_create_autocmd is not a function"
    elseif _G.__nvim_mcp_debug_autocmd_wrapper ~= nil then
        -- Another hook already wraps registration; skip instead of stacking.
        state.conflict = true
        state.skipped_reason = "another wrapper is already installed on vim.api.nvim_create_autocmd"
    else
        local registration_counter = 0
        local wrapped = function(event, opts)
            if type(opts) ~= "table" or type(opts.callback) ~= "function" then
                return original(event, opts)
            end
            registration_counter = registration_counter + 1
            local registration_id = registration_counter
            local user = opts.callback
            local info = debug.getinfo(user, "S")
            local source = info and info.source or nil
            if type(source) == "string" and source:sub(1, 1) == "@" then
                source = source:sub(2)
            elseif info then
                source = info.short_src or "?"
            else
                source = "?"
            end
            local definition = ("%s:%s"):format(source, info and tostring(info.linedefined) or "?")
            -- The event may be a list of events.
            local declared = type(event) == "table" and table.concat(event, ",") or tostring(event)
            -- Each registration gets its own record per actually fired event,
            -- so registering the same function twice never merges their stats.
            local records = {}
            local function record_for(actual_event)
                local key = tostring(registration_id) .. "|" .. tostring(actual_event)
                local record = records[key]
                if not record then
                    record = {
                        id = registration_id,
                        event = actual_event,
                        declared_event = declared,
                        pattern = opts.pattern,
                        group = opts.group,
                        definition = definition,
                        count = 0,
                        total_ms = 0,
                        max_ms = 0,
                        errors = 0,
                    }
                    records[key] = record
                    state.callbacks[key] = record
                end
                return record
            end
            local timed = function(args)
                local actual = type(args) == "table" and args.event or declared
                if type(actual) ~= "string" or actual == "" then
                    actual = declared
                end
                local record = record_for(actual)
                record.count = record.count + 1
                local start = vim.uv.hrtime()
                local results = pack(pcall(user, args))
                local elapsed = (vim.uv.hrtime() - start) / 1e6
                record.total_ms = record.total_ms + elapsed
                if elapsed > record.max_ms then
                    record.max_ms = elapsed
                end
                if not results[1] then
                    -- The original error is rethrown unchanged.
                    record.errors = record.errors + 1
                    error(results[2], 0)
                end
                return unpack_values(results, 2, results.n)
            end
            local copy = {}
            for key, value in pairs(opts) do
                copy[key] = value
            end
            copy.callback = timed
            return original(event, copy)
        end
        _G.__nvim_mcp_debug_autocmd_wrapper = wrapped
        vim.api.nvim_create_autocmd = wrapped
        state.wrapped = true
    end
end

if measures.lua then
    if jit and jit.profile then
        state.sampler.available = true
        local ok, err = pcall(jit.profile.start, "li1", function(thread, samples)
            local info = debug.getinfo(thread, "Sl")
            if info and info.short_src then
                local key = info.short_src .. ":" .. tostring(info.currentline)
                state.sampler.samples[key] = (state.sampler.samples[key] or 0) + samples
            end
        end)
        state.sampler.started = ok
        if not ok then
            state.sampler.error = tostring(err)
        end
    else
        state.sampler.error = "the LuaJIT profiler is not available"
    end
end
