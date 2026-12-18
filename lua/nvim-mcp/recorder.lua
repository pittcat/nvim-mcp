-- Target-side filtered capture recorder for a single authorized owner.
--
-- The module keeps a short bounded queue in target memory, records only the
-- granted scopes and never stores raw text typed in insert, command-line,
-- terminal, paste or prompt contexts. Rust pulls batches incrementally and
-- owns the longer-lived timeline and read window.

local M = {}

local sessions = {}
local MAX_ENTRIES = 512
local MAX_BYTES = 512 * 1024
local MAX_FIELD_BYTES = 2048
local MESSAGE_POLL_MS = 50
local ERROR_LINE_LIMIT = 1024

local function now_ms()
    if vim.uv and vim.uv.gettimeofday then
        local sec, usec = vim.uv.gettimeofday()
        return sec * 1000 + math.floor((usec or 0) / 1000)
    end
    return os.time() * 1000
end

local function has_scope(session, scope)
    return session.scope_set[scope] == true
end

local function encode_len(value)
    local ok, encoded = pcall(vim.json.encode, value)
    if ok and type(encoded) == "string" then
        return #encoded
    end
    return 256
end

local function truncate_text(text, limit)
    text = tostring(text or "")
    if #text <= limit then
        return text
    end
    return text:sub(1, math.max(1, limit - 16)) .. "...[truncated]"
end

local function sanitize_line(line)
    line = tostring(line or "")
    line = line:gsub("%c", " ")
    line = line:gsub("Not an editor command:.*", "Not an editor command: <redacted>")
    line = line:gsub("E%d+:%s*Not an editor command:.*", "E%d+: Not an editor command: <redacted>")
    return truncate_text(line, ERROR_LINE_LIMIT)
end

local function is_error_line(line)
    return line:match("^E%d+:") ~= nil
        or line:match("E%d+:%s") ~= nil
        or line:match("^Error executing") ~= nil
        or line:match("^Error detected") ~= nil
        or line:match("^Error in ") ~= nil
        or line:match("^vim%.[%w_]+ callback:") ~= nil
        or line:match("^lua:%d+:") ~= nil
end

local function is_stack_line(line)
    return line:match("^%s*stack traceback:") ~= nil
        or line:match("^%s+in function") ~= nil
        or line:match("^%s*%[C%]:") ~= nil
        or line:match("^%s+[%w_%./%-]+%.lua:%d+:") ~= nil
end

local function snapshot_dropped(session)
    local by_type = {}
    for kind, count in pairs(session.dropped_by_type or {}) do
        by_type[kind] = count
    end
    return {
        total = session.dropped_total or 0,
        by_type = by_type,
        from_seq = session.dropped_from_seq,
        to_seq = session.dropped_to_seq,
    }
end

local function append_gap(session, channel, reason, detail)
    local entry = {
        type = "coverage_gap",
        channel = channel,
        reason = reason,
        detail = detail and truncate_text(detail, MAX_FIELD_BYTES) or nil,
    }
    -- Gaps are bounded separately and also flow through the normal queue so
    -- the Rust timeline can report incomplete coverage instead of silence.
    local gap = {
        channel = channel,
        reason = reason,
        source_seq = (session.seq or 0) + 1,
        source_clock_ms = now_ms(),
    }
    session.gaps = session.gaps or {}
    if #session.gaps < 64 then
        session.gaps[#session.gaps + 1] = gap
    end
    if entry.reason == "collector_error" then
        session.collector_errors = (session.collector_errors or 0) + 1
    end
    return entry
end

local function drop_oldest(session)
    local oldest = table.remove(session.entries, 1)
    if not oldest then
        return false
    end
    local size = session.entry_sizes[1]
    table.remove(session.entry_sizes, 1)
    session.bytes = math.max(0, (session.bytes or 0) - (size or 0))
    session.dropped_total = (session.dropped_total or 0) + 1
    local kind = oldest.type or "unknown"
    session.dropped_by_type = session.dropped_by_type or {}
    session.dropped_by_type[kind] = (session.dropped_by_type[kind] or 0) + 1
    local seq = oldest.source_seq
    if seq then
        if not session.dropped_from_seq or seq < session.dropped_from_seq then
            session.dropped_from_seq = seq
        end
        if not session.dropped_to_seq or seq > session.dropped_to_seq then
            session.dropped_to_seq = seq
        end
    end
    return true
end

local function push_entry(session, entry)
    session.entries = session.entries or {}
    session.entry_sizes = session.entry_sizes or {}
    session.seq = (session.seq or 0) + 1
    entry.source_seq = session.seq
    entry.source_clock_ms = now_ms()
    local size = encode_len(entry)
    if size > MAX_BYTES then
        -- A single oversized metadata record is truncated rather than allowed
        -- to evict the whole bounded queue.
        for key, value in pairs(entry) do
            if type(value) == "string" and #value > 256 then
                entry[key] = truncate_text(value, 256)
            end
        end
        size = encode_len(entry)
    end
    while #session.entries > 0 and (#session.entries >= MAX_ENTRIES or (session.bytes or 0) + size > MAX_BYTES) do
        if not drop_oldest(session) then
            break
        end
    end
    if (session.bytes or 0) + size > MAX_BYTES then
        session.dropped_total = (session.dropped_total or 0) + 1
        local kind = entry.type or "unknown"
        session.dropped_by_type = session.dropped_by_type or {}
        session.dropped_by_type[kind] = (session.dropped_by_type[kind] or 0) + 1
        return
    end
    session.entries[#session.entries + 1] = entry
    session.entry_sizes[#session.entry_sizes + 1] = size
    session.bytes = (session.bytes or 0) + size
end

local function record_gap(session, channel, reason, detail)
    local entry = append_gap(session, channel, reason, detail)
    push_entry(session, entry)
end

local function guard(session, channel, fn)
    return function(...)
        if vim.g.nvim_mcp_recorder_fault == channel then
            record_gap(session, channel, "collector_error", "injected collector fault")
            if channel == "events_callback" or channel == "keys_callback" or channel == "errors_poll" then
                return
            end
        end
        local ok, err = pcall(fn, ...)
        if not ok then
            record_gap(session, channel, "collector_error", tostring(err))
        end
    end
end

local function install_events(session)
    local group = vim.api.nvim_create_augroup("nvim_mcp_capture_" .. session.handle_id, { clear = true })
    session.group = group
    local events = {
        "WinNew",
        "WinClosed",
        "WinEnter",
        "WinLeave",
        "BufEnter",
        "BufLeave",
        "ModeChanged",
    }
    local function record(kind, args)
        local entry = { type = "event", event = kind }
        if kind == "WinClosed" then
            entry.win = tonumber(args.match) or args.match
        elseif kind == "WinNew" or kind == "WinEnter" or kind == "WinLeave" then
            entry.win = vim.api.nvim_get_current_win()
        elseif kind == "ModeChanged" then
            entry.mode = truncate_text(args.match, 64)
        end
        if kind == "BufEnter" or kind == "BufLeave" then
            entry.buf = args.buf
            entry.win = vim.api.nvim_get_current_win()
        elseif kind ~= "ModeChanged" and kind ~= "WinClosed" then
            entry.buf = vim.api.nvim_get_current_buf()
        end
        if kind == "WinNew" or kind == "WinClosed" or kind == "WinEnter" or kind == "WinLeave" then
            entry.mode = vim.api.nvim_get_mode().mode
        end
        push_entry(session, entry)
    end
    vim.api.nvim_create_autocmd(events, {
        group = group,
        callback = guard(session, "events_callback", function(args)
            record(args.event, args)
        end),
    })
end

local function mapping_info(lhs, termcodes)
    local maps = vim.api.nvim_get_keymap("n")
    for _, map in ipairs(maps) do
        local map_terms = vim.api.nvim_replace_termcodes(map.lhs, true, false, true)
        if map.lhs == lhs or map_terms == termcodes or map_terms == lhs then
            return {
                lhs = map.lhs,
                noremap = map.noremap,
                recursive = map.noremap == false or map.noremap == 0,
            }
        end
    end
    return nil
end

local function install_keys(session)
    if type(vim.on_key) ~= "function" then
        return false
    end
    local filters = type(session.filters) == "table" and session.filters or {}
    local allow = filters.keymap_allowlist or filters.keymaps or {}
    if type(allow) ~= "table" then
        allow = {}
    end
    local allowlist = {}
    for _, item in ipairs(allow) do
        if type(item) == "string" then
            allowlist[#allowlist + 1] = {
                lhs = item,
                action = item,
                termcodes = vim.api.nvim_replace_termcodes(item, true, false, true),
            }
        elseif type(item) == "table" and type(item.lhs) == "string" then
            allowlist[#allowlist + 1] = {
                lhs = item.lhs,
                action = type(item.action) == "string" and item.action or item.lhs,
                termcodes = vim.api.nvim_replace_termcodes(item.lhs, true, false, true),
            }
        end
    end
    session.key_allowlist = allowlist
    session.key_namespace = vim.api.nvim_create_namespace("nvim_mcp_capture_keys_" .. session.handle_id)
    session.on_key_fn = guard(session, "keys_callback", function(key, typed)
        local _ = key
        local mode = vim.api.nvim_get_mode().mode
        -- Only normal mode can resolve an approved shortcut. Insert, command,
        -- terminal, prompt, visual and replace input is discarded, as is all
        -- raw typed text; a generic gap records that replay cannot capture it
        -- without storing any raw text.
        if mode ~= "n" then
            local key = mode:gsub("[^%w]", "_")
            local reason = "input_mode_" .. key
            if session.last_untrusted_key_mode ~= reason then
                session.last_untrusted_key_mode = reason
                record_gap(session, "keys", reason, "keys typed in " .. key .. " mode are not captured as replay steps")
            end
            return
        end
        -- `typed` is the pre-mapping key stream. Programmatic/synthetic input
        -- leaves it empty; because its origin cannot be determined safely it
        -- is dropped rather than attributed to the user or matched by guess.
        if type(typed) ~= "string" or typed == "" then
            session.synthetic_dropped = (session.synthetic_dropped or 0) + 1
            if not session.synthetic_key_gap then
                session.synthetic_key_gap = true
                record_gap(
                    session,
                    "keys",
                    "synthetic_or_paste_input",
                    "programmatic or paste input has no verifiable pre-mapping origin and is not captured as a replay step"
                )
            end
            return
        end
        for _, item in ipairs(allowlist) do
            if typed == item.termcodes or typed == item.lhs then
                local info = mapping_info(item.lhs, item.termcodes)
                local status = "unresolved"
                if info then
                    status = info.recursive and "recursive_unresolved" or "selected"
                end
                push_entry(session, {
                    type = "key",
                    action = truncate_text(item.action, 64),
                    mode = "normal",
                    mapping = status,
                    source = "unknown",
                })
                return
            end
        end
        session.unmatched_dropped = (session.unmatched_dropped or 0) + 1
        if not session.unmatched_key_gap then
            session.unmatched_key_gap = true
            record_gap(
                session,
                "keys",
                "unmatched_key",
                "normal-mode key is outside the allowlist and cannot be mapped to a trusted action"
            )
        end
    end)
    vim.on_key(session.on_key_fn, session.key_namespace)
    return true
end

local function read_messages()
    local ok, result = pcall(vim.api.nvim_exec2, "messages", { output = true })
    if not ok then
        return nil, tostring(result)
    end
    local output = result and result.output or ""
    local lines = vim.split(output, "\n", { plain = true, trimempty = true })
    return lines
end

local function same_prefix(prev, cur)
    if #prev > #cur then
        return false
    end
    for index = 1, #prev do
        if prev[index] ~= cur[index] then
            return false
        end
    end
    return true
end

local function poll_messages(session)
    local lines, error_message = read_messages()
    if not lines then
        record_gap(session, "errors_poll", "collector_error", error_message or "message history unreadable")
        return
    end
    local prev = session.messages_prev or {}
    local new_lines
    if same_prefix(prev, lines) then
        new_lines = {}
        for index = #prev + 1, #lines do
            new_lines[#new_lines + 1] = lines[index]
        end
    else
        -- History was cleared or replaced; the gap is explicit so absence of
        -- old errors must not be read as "no failures".
        record_gap(
            session,
            "errors_poll",
            "message_history_reset",
            string.format("previous=%d current=%d", #prev, #lines)
        )
        new_lines = lines
    end
    session.messages_prev = lines
    local last_error = nil
    for _, raw_line in ipairs(new_lines) do
        local line = sanitize_line(raw_line)
        if is_error_line(line) then
            local entry = {
                type = "error",
                source = "messages",
                message = line,
            }
            local code = line:match("(E%d+):")
            if code then
                entry.error_code = code
            end
            local file, lno = line:match("([%w_%./%-]+%.lua):(%d+):")
            if file then
                entry.file = truncate_text(file, 256)
                entry.line = tonumber(lno)
            end
            push_entry(session, entry)
            last_error = entry
        elseif last_error and is_stack_line(line) then
            last_error.stack =
                truncate_text((last_error.stack and (last_error.stack .. "\n") or "") .. line, MAX_FIELD_BYTES)
            last_error.stack_truncated = #last_error.stack >= MAX_FIELD_BYTES - 16
        end
    end
end

local function install_errors(session)
    local baseline = read_messages()
    session.messages_prev = baseline or {}
    session.messages_baseline = #session.messages_prev
    session.timer = vim.uv.new_timer()
    session.timer:start(
        MESSAGE_POLL_MS,
        MESSAGE_POLL_MS,
        vim.schedule_wrap(guard(session, "errors_poll", function()
            if sessions[session.handle_id] ~= session or session.state ~= "active" then
                return
            end
            poll_messages(session)
        end))
    )
end

local function get_runtime()
    local ok, rt = pcall(require, "nvim-mcp.runtime")
    if ok and type(rt) == "table" then
        return rt
    end
    return nil
end

local function runtime_coverage(session)
    if not session.runtime_mod then
        return nil
    end
    if session.runtime_final then
        return vim.deepcopy(session.runtime_final)
    end
    local rt = session.runtime_mod
    if type(rt.describe) ~= "function" then
        return nil
    end
    local ok, status = pcall(rt.describe, session.handle_id)
    if not ok or type(status) ~= "table" then
        return nil
    end
    local hook_state = status.hook_state
    if (hook_state == "replaced" or hook_state == "removed") and not session.hook_invalidity_reported then
        session.hook_invalidity_reported = true
        record_gap(
            session,
            "calls",
            hook_state == "replaced" and "hook_replaced" or "hook_removed",
            "the Lua debug hook is no longer owned by this capture"
        )
    end
    return status
end

local function detach_collectors(session)
    if session.runtime_active then
        local rt = session.runtime_mod or get_runtime()
        if rt and type(rt.stop) == "function" then
            local ok, result = pcall(rt.stop, session.handle_id)
            if ok and type(result) == "table" then
                session.runtime_final = result
            end
        end
        session.runtime_active = false
    end
    if session.group then
        pcall(vim.api.nvim_del_augroup_by_id, session.group)
        session.group = nil
    end
    if session.on_key_fn then
        pcall(vim.on_key, nil, session.key_namespace)
        session.on_key_fn = nil
    end
    if session.timer then
        pcall(function()
            session.timer:stop()
            session.timer:close()
        end)
        session.timer = nil
    end
end

function M.capabilities()
    local rt = get_runtime()
    local runtime_available = rt ~= nil and type(rt.available) == "function" and rt.available() == true
    return {
        events = true,
        errors = true,
        ui = true,
        keys = type(vim.on_key) == "function",
        calls = runtime_available,
        variables = runtime_available and type(rt.breakpoint_set) == "function",
    }
end

function M.start(opts)
    if type(opts) ~= "table" or type(opts.handle_id) ~= "string" or opts.handle_id == "" then
        return { error = { code = "invalid_params", message = "handle_id is required" } }
    end
    local handle_id = opts.handle_id
    if sessions[handle_id] then
        M.release(handle_id, "replaced")
    end
    local scope_set = {}
    for _, scope in ipairs(opts.scopes or {}) do
        scope_set[scope] = true
    end
    local session = {
        handle_id = handle_id,
        session_id = opts.session_id,
        scopes = vim.deepcopy(opts.scopes or {}),
        scope_set = scope_set,
        filters = opts.filters or {},
        entries = {},
        entry_sizes = {},
        bytes = 0,
        seq = 0,
        dropped_total = 0,
        dropped_by_type = {},
        consumed_total = 0,
        gaps = {},
        state = "active",
        started_at_ms = now_ms(),
        expires_at_ms = opts.expires_at_ms,
    }
    sessions[handle_id] = session
    local runtime_started = nil
    if has_scope(session, "calls") or has_scope(session, "variables") then
        local rt = get_runtime()
        if not rt or type(rt.start) ~= "function" or not rt.available() then
            detach_collectors(session)
            sessions[handle_id] = nil
            return {
                error = {
                    code = "unsupported_capability",
                    message = "Lua runtime is unavailable in this target",
                },
            }
        end
        local result = rt.start(handle_id, {
            filters = session.filters,
            cwd = vim.fn.getcwd(),
            calls = has_scope(session, "calls"),
            variables = has_scope(session, "variables"),
            emit = function(entry)
                if sessions[handle_id] == session then
                    push_entry(session, entry)
                end
            end,
            gap = function(channel, reason, detail)
                if sessions[handle_id] == session then
                    record_gap(session, channel, reason, detail)
                end
            end,
        })
        if type(result) == "table" and result.error then
            detach_collectors(session)
            sessions[handle_id] = nil
            return { error = result.error }
        end
        session.runtime_mod = rt
        session.runtime_active = true
        session.runtime_start = result
        runtime_started = result
    end
    if has_scope(session, "events") then
        install_events(session)
    end
    local keys_available = false
    if has_scope(session, "keys") then
        keys_available = install_keys(session)
    end
    if has_scope(session, "errors") then
        install_errors(session)
    end
    local coverage = {
        caught_exceptions = "caught Lua exceptions without a message are not observable in message history",
        ui = "UI frames are retained by the MCP server frame history and are not queued as target events",
        keys = "only allowlisted normal-mode shortcuts are recorded as action identifiers; source is always unknown",
        input_text = "insert, command-line, terminal, prompt and pasted text is never stored",
    }
    if runtime_started and runtime_started.coverage then
        if runtime_started.coverage.calls_enabled ~= false then
            coverage.calls = runtime_started.coverage
        end
        if runtime_started.coverage.variables_enabled == true then
            coverage.variables = runtime_started.coverage
        end
    end
    return {
        started = true,
        handle_id = handle_id,
        scopes = session.scopes,
        keys = keys_available,
        queue = { max_entries = MAX_ENTRIES, max_bytes = MAX_BYTES },
        coverage = coverage,
    }
end

function M.stop(handle_id, reason)
    local session = sessions[handle_id]
    if not session then
        return { stopped = false, reason = "unknown session" }
    end
    if session.state == "stopped" then
        return { stopped = true, already_stopped = true, state = session.state }
    end
    detach_collectors(session)
    session.state = "stopped"
    session.stop_reason = reason
    session.stopped_at_ms = now_ms()
    return { stopped = true, state = session.state, stop_reason = reason }
end

function M.mark(handle_id, label)
    local session = sessions[handle_id]
    if not session then
        return { marked = false, reason = "unknown capture session" }
    end
    if session.state ~= "active" then
        return { marked = false, reason = "capture is not recording", state = session.state }
    end
    local marker = {
        type = "marker",
        origin = "local",
        source = "editor",
        label = truncate_text(label and tostring(label) or "local-marker", 256),
    }
    push_entry(session, marker)
    return { marked = true, marker = vim.deepcopy(marker), source_seq = marker.source_seq }
end

function M.release(handle_id, reason)
    local session = sessions[handle_id]
    if not session then
        return { released = false, handle_id = handle_id }
    end
    detach_collectors(session)
    session.state = "released"
    -- Dropping the table drops every queued event, gap and baseline copy.
    sessions[handle_id] = nil
    session.entries = nil
    session.entry_sizes = nil
    session.messages_prev = nil
    return { released = true, handle_id = handle_id, reason = reason }
end

function M.pull(handle_id, after_seq, limit, consume)
    local session = sessions[handle_id]
    local after = tonumber(after_seq) or 0
    if not session then
        return {
            entries = {},
            next_seq = after,
            dropped = { total = 0, by_type = {} },
            gaps = {},
            state = "absent",
            queue = {
                count = 0,
                bytes = 0,
                source_total = 0,
                consumed_total = 0,
                max_entries = MAX_ENTRIES,
                max_bytes = MAX_BYTES,
            },
        }
    end
    local calls_coverage = runtime_coverage(session)
    local suspended_runtime = nil
    if session.runtime_mod and type(session.runtime_mod.suspend) == "function" then
        local ok_suspend, suspended = pcall(session.runtime_mod.suspend, session.handle_id)
        if ok_suspend and type(suspended) == "table" and suspended.suspended then
            suspended_runtime = session.runtime_mod
        end
    end
    local max_entries = math.max(1, math.min(tonumber(limit) or 200, MAX_ENTRIES))
    local entries = {}
    local next_seq = after
    local last_returned_seq = after
    for _, entry in ipairs(session.entries or {}) do
        local seq = tonumber(entry.source_seq) or 0
        if seq > after then
            -- The RPC layer serializes returned tables; avoid deep-copying
            -- every queued entry on the target's single Lua thread.
            entries[#entries + 1] = entry
            next_seq = seq
            last_returned_seq = seq
            if #entries >= max_entries then
                break
            end
        end
    end
    if consume == true then
        -- Consumed entries are released from the short target queue. Events
        -- at or below the acknowledgement cursor were already delivered.
        local retained = {}
        local retained_sizes = {}
        local retained_bytes = 0
        local consumed_now = 0
        for index, entry in ipairs(session.entries or {}) do
            local seq = tonumber(entry.source_seq) or 0
            if seq <= last_returned_seq then
                consumed_now = consumed_now + 1
            else
                retained[#retained + 1] = entry
                local size = session.entry_sizes and session.entry_sizes[index] or encode_len(entry)
                retained_sizes[#retained_sizes + 1] = size
                retained_bytes = retained_bytes + size
            end
        end
        session.entries = retained
        session.entry_sizes = retained_sizes
        session.bytes = retained_bytes
        session.consumed_total = (session.consumed_total or 0) + consumed_now
    end
    local coverage = {
        caught_exceptions = "caught Lua exceptions without a message are not observable in message history",
        ui = "UI frames are retained by the MCP server frame history and are not queued as target events",
        keys = "only allowlisted normal-mode shortcuts are recorded as action identifiers; source is always unknown",
        input_text = "insert, command-line, terminal, prompt and pasted text is never stored",
    }
    if suspended_runtime and type(suspended_runtime.resume) == "function" then
        pcall(suspended_runtime.resume, session.handle_id)
    end
    if calls_coverage then
        if calls_coverage.calls_enabled ~= false then
            coverage.calls = calls_coverage
        end
        if calls_coverage.variables_enabled == true then
            coverage.variables = calls_coverage
        end
    end
    return {
        entries = entries,
        next_seq = next_seq,
        state = session.state,
        dropped = snapshot_dropped(session),
        gaps = vim.deepcopy(session.gaps or {}),
        coverage = coverage,
        queue = {
            count = #(session.entries or {}),
            bytes = session.bytes or 0,
            source_total = session.seq or 0,
            consumed_total = session.consumed_total or 0,
            max_entries = MAX_ENTRIES,
            max_bytes = MAX_BYTES,
        },
    }
end

function M.consume(handle_id, upto_seq)
    local session = sessions[handle_id]
    if not session then
        return {
            consumed = false,
            reason = "unknown capture session",
            consumed_total = 0,
            state = "absent",
            queue = {
                count = 0,
                bytes = 0,
                source_total = 0,
                consumed_total = 0,
                max_entries = MAX_ENTRIES,
                max_bytes = MAX_BYTES,
            },
        }
    end
    local upto = tonumber(upto_seq) or 0
    local retained = {}
    local retained_sizes = {}
    local retained_bytes = 0
    local consumed_now = 0
    for index, entry in ipairs(session.entries or {}) do
        local seq = tonumber(entry.source_seq) or 0
        if seq <= upto then
            consumed_now = consumed_now + 1
        else
            retained[#retained + 1] = entry
            local size = session.entry_sizes and session.entry_sizes[index] or encode_len(entry)
            retained_sizes[#retained_sizes + 1] = size
            retained_bytes = retained_bytes + size
        end
    end
    session.entries = retained
    session.entry_sizes = retained_sizes
    session.bytes = retained_bytes
    session.consumed_total = (session.consumed_total or 0) + consumed_now
    return {
        consumed = true,
        upto_seq = upto,
        consumed_total = session.consumed_total,
        state = session.state,
        next_seq = session.seq or 0,
        queue = {
            count = #retained,
            bytes = retained_bytes,
            source_total = session.seq or 0,
            consumed_total = session.consumed_total,
            max_entries = MAX_ENTRIES,
            max_bytes = MAX_BYTES,
        },
    }
end

function M.snapshot(handle_id)
    return M.pull(handle_id, 0, MAX_ENTRIES)
end

function M.reset_for_tests()
    for handle_id, session in pairs(sessions) do
        detach_collectors(session)
        sessions[handle_id] = nil
    end
    sessions = {}
end

return M
