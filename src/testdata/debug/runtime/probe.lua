-- U2 feasibility fixture. Runs inside a disposable Neovim process.
-- Marker comments (`probe-hit:*`) identify executable lines checked by the
-- Rust probe; the hook itself never reads files or invokes RPC.
local probe_mode = os.getenv("NVIM_MCP_PROBE_MODE") or "suite"

local M = {}
M.sink = nil

local fixture_source = debug.getinfo(1, "S").source

local function fixture_lines()
    local path = fixture_source:sub(1, 1) == "@" and fixture_source:sub(2) or nil
    local markers = {}
    if not path then
        return markers
    end
    local index = 0
    for line in io.lines(path) do
        index = index + 1
        local name = line:match("probe%-hit:([%w%-]+)")
        if name then
            markers[name] = index
        end
    end
    return markers
end

-- Function fixtures used by both the dependency-free feasibility suite and
-- the OSV/DAP tests (loaded with NVIM_MCP_PROBE_MODE=library).
function M.sync_function(width)
    local msg = "width=" .. tostring(width) -- probe-hit:sync
    if width == 0 then
        return nil -- probe-hit:sync-zero
    end
    return msg
end

function M.scheduled_callback()
    M.sink = "scheduled" -- probe-hit:scheduled
    return M.sink
end

local function tail_target(depth)
    local value = depth + 1 -- probe-hit:tail
    return value
end

function M.tail_caller()
    return tail_target(1)
end

function M.coroutine_body()
    local value = 7 -- probe-hit:coroutine
    return value
end

function M.coroutine_driver(set_hook, hook)
    local co = coroutine.create(M.coroutine_body)
    if set_hook then
        debug.sethook(co, hook, "crl", 0)
    end
    local ok, value = coroutine.resume(co)
    return ok, value
end

function M.osv_leaf(value)
    local doubled = value * 2 -- probe-hit:osv-leaf
    return doubled
end

function M.osv_workflow(width)
    local width_copy = width -- probe-hit:osv-start
    local result = M.osv_leaf(width_copy) -- probe-hit:osv-call
    local summary = "done" -- probe-hit:osv-after
    return summary .. ":" .. tostring(result) -- probe-hit:osv-return
end

local snapshot_config = { width = 0, label = "known-config" }

function M.snapshot_probe(width)
    local state = { width = width, nested = { value = 7 } }
    local marker = state.width
    snapshot_config.width = width
    return marker, state, snapshot_config
end

function M.workload(iterations)
    local sum = 0
    for i = 1, iterations do
        sum = sum + (i % 7)
    end
    return sum
end

if probe_mode == "library" then
    return M
end

local results = {
    environment = {
        nvim = tostring(vim.version()),
        lua = _VERSION,
        luajit = jit and jit.version or "none",
        os = vim.uv.os_uname().sysname,
        arch = vim.uv.os_uname().machine,
        fixture = fixture_source,
    },
    markers = fixture_lines(),
}

local function safe_value(value)
    local kind = type(value)
    if kind == "nil" or kind == "boolean" or kind == "number" then
        return kind, value
    elseif kind == "string" then
        return kind, #value <= 64 and value or (value:sub(1, 61) .. "...")
    elseif kind == "function" then
        local info = debug.getinfo(value, "S")
        return "function", info and info.short_src or "?"
    else
        return kind, tostring(value):sub(1, 64)
    end
end

local function make_collector()
    local hits = { n = 0 }
    local function hook(event, line)
        local info = debug.getinfo(2, "Slnf")
        if not info then
            return
        end
        -- Only inspect this fixture and its delayed chunk; Neovim's own Lua
        -- code runs while scheduled callbacks and waits are pumped.
        if info.source ~= fixture_source and info.source ~= "@probe-delayed.lua" then
            return
        end
        if (hits.n or 0) >= 2000 then
            return
        end
        local locals = {}
        local index = 1
        while true do
            local name, value = debug.getlocal(2, index)
            if not name then
                break
            end
            if not name:match("^%(") then
                local kind, text = safe_value(value)
                locals[name] = { kind = kind, value = text }
            end
            index = index + 1
        end
        local frames = {}
        for level = 2, 5 do
            local frame = debug.getinfo(level, "Snf")
            if not frame then
                frames[#frames + 1] = { level = level, missing = true }
            else
                frames[#frames + 1] = {
                    level = level,
                    source = frame.source,
                    currentline = frame.currentline,
                    linedefined = frame.linedefined,
                    name = frame.name,
                    namewhat = frame.namewhat,
                    what = frame.what,
                }
            end
        end
        local n = (hits.n or 0) + 1
        hits.n = n
        hits[n] = {
            event = event,
            line = line,
            source = info.source,
            name = info.name,
            namewhat = info.namewhat,
            what = info.what,
            locals = locals,
            frames = frames,
        }
    end
    return hook, hits
end

local function clear_hits(hits)
    for i = 1, hits.n or 0 do
        hits[i] = nil
    end
    hits.n = 0
end

local function marker_hits(hits, marker)
    local line = results.markers[marker]
    local count = 0
    for index = 1, hits.n or 0 do
        local hit = hits[index]
        if hit.event == "line" and hit.line == line and hit.source == fixture_source then
            count = count + 1
        end
    end
    return count, line
end

local function first_marker_hit(hits, marker)
    local line = results.markers[marker]
    for index = 1, hits.n or 0 do
        local hit = hits[index]
        if hit.event == "line" and hit.line == line and hit.source == fixture_source then
            return hit
        end
    end
    return nil
end

local function summarize_hits(hits)
    local events = {}
    local lines = {}
    for index = 1, hits.n or 0 do
        local hit = hits[index]
        events[hit.event] = (events[hit.event] or 0) + 1
        if hit.event == "line" and #lines < 40 then
            lines[#lines + 1] = { source = hit.source, line = hit.line }
        end
    end
    return { total = hits.n or 0, events = events, lines = lines }
end

-- P01: built-in debug.sethook across execution forms.
do
    local hook, hits = make_collector()
    local p01 = {}

    debug.sethook(hook, "crl", 0)
    local sync_result = M.sync_function(7)
    local sync_message = M.sync_function(0)
    local sync_count, sync_line = marker_hits(hits, "sync")
    local sync_hit = first_marker_hit(hits, "sync")
    p01.sync = {
        result = sync_result,
        zero_result = sync_message,
        expected_line = sync_line,
        marker_hits = sync_count,
        locals = sync_hit and sync_hit.locals or {},
        frames = sync_hit and sync_hit.frames or {},
        summary = summarize_hits(hits),
    }
    clear_hits(hits)

    local delayed_code = table.concat({
        "local function delayed(n)",
        "  local total = 0",
        "  for i = 1, n do",
        "    total = total + i",
        "  end",
        "  return total",
        "end",
        "return delayed(2)",
    }, "\n")
    local loader = loadstring or load
    local delayed_chunk = assert(loader(delayed_code, "@probe-delayed.lua"))
    local delayed_result = delayed_chunk()
    local delayed_lines = {}
    local delayed_source = nil
    for index = 1, hits.n or 0 do
        local hit = hits[index]
        if hit.event == "line" and hit.source == "@probe-delayed.lua" then
            delayed_source = hit.source
            delayed_lines[#delayed_lines + 1] = hit.line
        end
    end
    p01.delayed = {
        result = delayed_result,
        source = delayed_source,
        lines = delayed_lines,
        summary = summarize_hits(hits),
    }
    clear_hits(hits)

    local scheduled_done = false
    vim.schedule(function()
        scheduled_done = M.scheduled_callback() == "scheduled"
    end)
    vim.wait(500, function()
        return scheduled_done
    end, 10)
    local scheduled_count, scheduled_line = marker_hits(hits, "scheduled")
    p01.scheduled = {
        done = scheduled_done,
        expected_line = scheduled_line,
        marker_hits = scheduled_count,
        summary = summarize_hits(hits),
    }
    clear_hits(hits)

    local co = coroutine.create(M.coroutine_body)
    local ok, value = coroutine.resume(co)
    local inherited_count, coroutine_line = marker_hits(hits, "coroutine")
    clear_hits(hits)
    local ok_explicit, ok_driver, explicit_value = pcall(M.coroutine_driver, true, hook)
    local explicit_count = marker_hits(hits, "coroutine")
    p01.coroutine = {
        ok = ok,
        value = value,
        expected_line = coroutine_line,
        inherited_hits = inherited_count,
        explicit_set_hook = ok_explicit,
        explicit_ok = ok_driver,
        explicit_value = explicit_value,
        explicit_hits = explicit_count,
        summary = summarize_hits(hits),
    }
    clear_hits(hits)

    local tail_result = M.tail_caller()
    local tail_hit = first_marker_hit(hits, "tail")
    p01.tail = {
        result = tail_result,
        expected_line = results.markers["tail"],
        locals = tail_hit and tail_hit.locals or {},
        frames = tail_hit and tail_hit.frames or {},
        summary = summarize_hits(hits),
    }
    debug.sethook()
    results.p01 = p01
end

-- P02: pre-existing hooks are never replaced; removal only clears our own hook.
do
    local p02 = {}
    local external_calls = 0
    local function external_hook()
        external_calls = external_calls + 1
    end
    local function try_install_collector(collector)
        local existing = debug.gethook()
        if existing ~= nil then
            return { status = "conflict", installed = false }, nil
        end
        debug.sethook(collector, "crl", 0)
        return { status = "installed", installed = true }, collector
    end
    local function remove_collector(sentinel)
        if debug.gethook() ~= sentinel then
            return { status = "hook_replaced", removed = false }
        end
        debug.sethook()
        return { status = "removed", removed = true }
    end

    debug.sethook(external_hook, "l", 2)
    local before_fn, before_mask, before_count = debug.gethook()
    local collector, hits = make_collector()
    local attempt, _ = try_install_collector(collector)
    local after_fn, after_mask, after_count = debug.gethook()
    local before_calls = external_calls
    local conflict_result = M.sync_function(1)
    p02.conflict = {
        status = attempt.status,
        installed = attempt.installed,
        function_preserved = rawequal(before_fn, after_fn),
        mask = { before = before_mask, after = after_mask, preserved = before_mask == after_mask },
        count = { before = before_count, after = after_count, preserved = before_count == after_count },
        collector_hits = hits.n or 0,
        external_calls_before = before_calls,
        external_calls_after = external_calls - before_calls,
        callback_fired = external_calls > before_calls,
        result = conflict_result,
    }
    debug.sethook()
    clear_hits(hits)

    local own_attempt, sentinel = try_install_collector(collector)
    local own_result = M.sync_function(2)
    local own_hits = hits.n or 0
    local remove_result = remove_collector(sentinel)
    local hook_after_remove = debug.gethook()
    clear_hits(hits)
    local after_remove_result = M.sync_function(3)
    p02.own_install = {
        status = own_attempt.status,
        installed = own_attempt.installed,
        hits = own_hits,
        remove_status = remove_result.status,
        removed = remove_result.removed,
        hook_after_remove = hook_after_remove == nil and "nil" or "present",
        hits_after_remove = hits.n or 0,
        result = own_result,
        after_remove_result = after_remove_result,
    }
    clear_hits(hits)

    local install_again, sentinel2 = try_install_collector(collector)
    debug.sethook(external_hook, "l", 2)
    local replaced_external_calls = 0
    local function count_wrapper()
        replaced_external_calls = replaced_external_calls + 1
        external_hook()
    end
    debug.sethook(count_wrapper, "l", 2)
    local replacement_remove = remove_collector(sentinel2)
    local final_fn, final_mask, final_count = debug.gethook()
    local wrapper_result = M.sync_function(4)
    p02.replacement = {
        install_status = install_again.status,
        install_ok = install_again.installed,
        remove_status = replacement_remove.status,
        removed = replacement_remove.removed,
        hook_preserved = rawequal(final_fn, count_wrapper),
        mask = final_mask,
        count = final_count,
        non_own_calls = replaced_external_calls,
        non_own_callback_fired = replaced_external_calls > 0,
        result = wrapper_result,
    }
    debug.sethook()
    results.p02 = p02
end

-- P06: raw latency and CPU samples for the same workload with hook off/on.
do
    local iterations = 20000
    local warmup = 2
    local samples = 5
    local hook_events = 0
    local function minimal_hook()
        hook_events = hook_events + 1
    end
    local function measure(mode)
        if mode == "off" then
            debug.sethook()
        else
            debug.sethook(minimal_hook, "l", 0)
            if mode == "on_flush" and jit and jit.flush then
                jit.flush()
            end
        end
        hook_events = 0
        local wall_start = vim.uv.hrtime()
        local cpu_start = os.clock()
        local value = M.workload(iterations)
        local wall_ms = (vim.uv.hrtime() - wall_start) / 1e6
        local cpu_ms = (os.clock() - cpu_start) * 1000
        debug.sethook()
        return { wall_ms = wall_ms, cpu_ms = cpu_ms, value = value, hook_events = hook_events }
    end
    for _ = 1, warmup do
        measure("off")
        measure("on_flush")
    end
    local off = {}
    local on_flush = {}
    local on_hot = {}
    for _ = 1, samples do
        -- off first leaves a hot JIT trace for on_hot; on_flush then flushes
        -- the trace so line events cover the whole workload.
        off[#off + 1] = measure("off")
        on_hot[#on_hot + 1] = measure("on_hot")
        on_flush[#on_flush + 1] = measure("on_flush")
    end
    local function median(values)
        local copy = {}
        for i, item in ipairs(values) do
            copy[i] = item
        end
        table.sort(copy)
        local middle = math.floor((#copy + 1) / 2)
        if #copy % 2 == 0 then
            return (copy[middle] + copy[middle + 1]) / 2
        end
        return copy[middle]
    end
    local function field(list, key)
        local values = {}
        for _, item in ipairs(list) do
            values[#values + 1] = item[key]
        end
        return values
    end
    results.p06 = {
        iterations = iterations,
        warmup = warmup,
        samples = samples,
        hook_mask = "l",
        jit_flush_supported = jit and jit.flush ~= nil or false,
        off = off,
        on_flush = on_flush,
        on_hot = on_hot,
        median_wall_ms = {
            off = median(field(off, "wall_ms")),
            on_flush = median(field(on_flush, "wall_ms")),
            on_hot = median(field(on_hot, "wall_ms")),
        },
        median_cpu_ms = {
            off = median(field(off, "cpu_ms")),
            on_flush = median(field(on_flush, "cpu_ms")),
            on_hot = median(field(on_hot, "cpu_ms")),
        },
        median_hook_events = {
            off = median(field(off, "hook_events")),
            on_flush = median(field(on_flush, "hook_events")),
            on_hot = median(field(on_hot, "hook_events")),
        },
    }
end

io.stdout:write(vim.json.encode(results) .. "\n")
