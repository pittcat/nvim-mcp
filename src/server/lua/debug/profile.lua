-- Reads the instrumentation installed by instrument.lua in an experiment
-- instance. It never instruments anything itself.
local params = vim.json.decode(...)

local function opt(value)
    if value == nil or value == vim.NIL then
        return nil
    end
    return value
end

local state = rawget(_G, "__nvim_mcp_debug_profile")

local function heap()
    return { data = { heap_kb = collectgarbage("count") }, warnings = {} }
end

local function report()
    if type(state) ~= "table" then
        return {
            data = {
                wrapped = false,
                conflict = false,
                skipped_reason = "instrumentation is not installed in this instance",
                callbacks = {},
                heap_kb = collectgarbage("count"),
                sampler = { available = false, started = false, top = {} },
            },
            warnings = {},
        }
    end

    local callbacks = {}
    for _, record in pairs(state.callbacks) do
        table.insert(callbacks, record)
    end
    table.sort(callbacks, function(a, b)
        if a.event ~= b.event then
            return tostring(a.event) < tostring(b.event)
        end
        if tostring(a.definition) ~= tostring(b.definition) then
            return tostring(a.definition) < tostring(b.definition)
        end
        return tostring(a.id) < tostring(b.id)
    end)

    local top = {}
    for location, samples in pairs(state.sampler.samples or {}) do
        table.insert(top, { location = location, samples = samples })
    end
    table.sort(top, function(a, b)
        if a.samples ~= b.samples then
            return a.samples > b.samples
        end
        return a.location < b.location
    end)
    while #top > 50 do
        table.remove(top)
    end

    return {
        data = {
            wrapped = state.wrapped,
            conflict = state.conflict,
            skipped_reason = state.skipped_reason,
            callbacks = callbacks,
            heap_kb = collectgarbage("count"),
            sampler = {
                available = state.sampler.available,
                started = state.sampler.started,
                error = state.sampler.error,
                interval_ms = 1,
                top = top,
            },
        },
        warnings = {},
    }
end

local op = opt(params.op) or "report"
if op == "heap" then
    return heap()
elseif op == "report" then
    return report()
end
return { error = { code = "invalid_params", message = "unknown op: " .. tostring(op) } }
