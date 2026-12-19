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

local MAX_MESSAGE_FINGERPRINTS = 2048
local MAX_STACK_LOCATIONS = 8

-- Only bounded, non-reversible fingerprints of message lines are retained for
-- incremental comparison. Raw message text (which can contain search terms or
-- user input) is never stored in the session, gap details or emitted events.
local function fingerprint_line(line)
    local h1 = 2166136261
    local h2 = 5381
    for index = 1, #line do
        local byte = line:byte(index)
        h1 = (h1 * 33 + byte) % 4294967291
        h2 = (h2 * 131 + byte) % 4294967291
    end
    return { h1 = h1, h2 = h2, len = #line }
end

local function fingerprint_list(lines)
    local start = math.max(1, #lines - MAX_MESSAGE_FINGERPRINTS + 1)
    local fingerprints = {}
    for index = start, #lines do
        fingerprints[#fingerprints + 1] = fingerprint_line(lines[index])
    end
    return {
        count = #lines,
        base = start - 1,
        items = fingerprints,
    }
end

local function same_prefix(prev, lines)
    if type(prev) ~= "table" or type(prev.items) ~= "table" then
        return false
    end
    if #lines < prev.count then
        return false
    end
    for offset, expected in ipairs(prev.items) do
        local raw = lines[prev.base + offset]
        if raw == nil then
            return false
        end
        local actual = fingerprint_line(raw)
        if actual.h1 ~= expected.h1 or actual.h2 ~= expected.h2 or actual.len ~= expected.len then
            return false
        end
    end
    return true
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

local function error_class(line)
    if line:match("^Error executing") ~= nil then
        return "runtime_error"
    elseif line:match("^Error detected") ~= nil then
        return "editor_error"
    elseif line:match("^Error in ") ~= nil then
        return "callback_error"
    elseif line:match("^vim%.[%w_]+ callback:") ~= nil then
        return "vim_callback_error"
    elseif line:match("^lua:%d+:") ~= nil then
        return "lua_error"
    elseif line:match("E%d+:") ~= nil then
        return "editor_error"
    end
    return "error"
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
        local ok = pcall(fn, ...)
        if not ok then
            record_gap(session, channel, "collector_error", "collector callback raised an error")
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

local function poll_messages(session)
    local lines = read_messages()
    if not lines then
        record_gap(session, "errors_poll", "collector_error", "message history could not be read")
        return
    end
    local prev = session.messages_prev
    local new_start = 1
    if same_prefix(prev, lines) then
        new_start = prev.count + 1
    else
        -- History was cleared or replaced; the gap is explicit so absence of
        -- old errors must not be read as "no failures". Previous count is kept
        -- as a count only; no historical text is retained.
        local previous = type(prev) == "table" and prev.count or 0
        record_gap(
            session,
            "errors_poll",
            "message_history_reset",
            string.format("previous=%d current=%d", previous, #lines)
        )
        new_start = 1
    end
    session.messages_prev = fingerprint_list(lines)
    local last_error = nil
    for index = new_start, #lines do
        local raw_line = lines[index]
        local line = tostring(raw_line or "")
        if is_error_line(line) then
            local code = line:match("(E%d+):") or line:match("(E%d+)")
            local class = error_class(line)
            local entry = {
                type = "error",
                source = "messages",
                error_class = class,
                message_redacted = true,
                message = code and (code .. ": error details withheld (message text redacted)")
                    or "error details withheld (message text redacted)",
            }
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
            local file, lno = line:match("([%w_%./%-]+%.lua):(%d+):")
            local locations = last_error.stack_locations
            if not locations then
                locations = {}
                last_error.stack_locations = locations
            end
            if file and #locations < MAX_STACK_LOCATIONS then
                locations[#locations + 1] = { file = truncate_text(file, 256), line = tonumber(lno) }
            elseif #locations >= MAX_STACK_LOCATIONS then
                last_error.stack_truncated = true
            end
        end
    end
end

local function install_errors(session)
    local baseline = read_messages()
    session.messages_prev = baseline and fingerprint_list(baseline) or fingerprint_list({})
    session.messages_baseline = baseline and #baseline or 0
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
        local ok_start, result = pcall(rt.start, handle_id, {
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
        if not ok_start then
            detach_collectors(session)
            sessions[handle_id] = nil
            return {
                error = {
                    code = "collector_install_failed",
                    message = "Lua runtime collector failed to start",
                },
            }
        end
        if type(result) ~= "table" or result.error then
            detach_collectors(session)
            sessions[handle_id] = nil
            return {
                error = (type(result) == "table" and result.error) or {
                    code = "collector_install_failed",
                    message = "Lua runtime collector returned no receipt",
                },
            }
        end
        session.runtime_mod = rt
        session.runtime_active = true
        session.runtime_start = result
        runtime_started = result
    end
    local ok_install = pcall(function()
        if has_scope(session, "events") then
            install_events(session)
        end
    end)
    if not ok_install then
        detach_collectors(session)
        sessions[handle_id] = nil
        return {
            error = {
                code = "collector_install_failed",
                message = "event collector failed to start",
            },
        }
    end
    local keys_available = false
    if has_scope(session, "keys") then
        local ok_keys, installed = pcall(install_keys, session)
        keys_available = ok_keys and installed == true
        if not keys_available then
            detach_collectors(session)
            sessions[handle_id] = nil
            return {
                error = {
                    code = "unsupported_capability",
                    message = "approved key capture is unavailable in this target",
                },
            }
        end
    end
    if has_scope(session, "errors") then
        local ok_errors = pcall(install_errors, session)
        if not ok_errors then
            detach_collectors(session)
            sessions[handle_id] = nil
            return {
                error = {
                    code = "collector_install_failed",
                    message = "error collector failed to start",
                },
            }
        end
    end
    session.state = "active"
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
    session.messages_baseline = nil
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
