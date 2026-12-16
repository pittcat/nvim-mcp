local params_raw = ...
local function sanitize(value)
    if value == vim.NIL then
        return nil
    end
    if type(value) == "table" then
        local result = {}
        for key, item in pairs(value) do
            local cleaned = sanitize(item)
            if cleaned ~= nil then
                result[key] = cleaned
            end
        end
        return result
    end
    return value
end
local params = sanitize(vim.json.decode(params_raw))
local uv = vim.uv or vim.loop
local STATE_KEY = "nvim_mcp.events_state"
local MAX_ITEMS = 200
local MAX_MESSAGE_BYTES = 300

local function encode(value)
    return vim.json.encode(value)
end

local function ok(result)
    return encode({ ok = true, result = result })
end

local function fail(code, message, observed)
    return encode({
        ok = false,
        error = { code = code, message = message, observed = observed },
    })
end

local function utf8_truncate(text, max_bytes)
    if type(text) ~= "string" or #text <= max_bytes then
        return text
    end
    local limit = max_bytes
    while limit > 0 do
        local next_byte = text:byte(limit + 1)
        if next_byte == nil or next_byte < 0x80 or next_byte > 0xBF then
            break
        end
        limit = limit - 1
    end
    return text:sub(1, limit)
end

local function hash_text(text)
    local ok_hash, digest = pcall(vim.fn.sha256, text)
    if ok_hash and type(digest) == "string" and digest ~= "" then
        return digest
    end
    return tostring(#text) .. ":" .. text:sub(1, 160)
end

local function ensure_state()
    local state = package.loaded[STATE_KEY]
    if state == nil then
        state = { channels = {} }
        package.loaded[STATE_KEY] = state
    end
    return state
end

local function request_channel()
    local chan = params.channel
    if type(chan) == "number" and chan > 0 and chan % 1 == 0 then
        return chan
    end
    return nil
end

local function channel_valid(chan)
    local info_ok, info = pcall(vim.api.nvim_get_chan_info, chan)
    return info_ok and type(info) == "table" and info.id == chan
end

local function active_selection()
    local buf = vim.api.nvim_get_current_buf()
    local mode = vim.api.nvim_get_mode().mode
    if mode ~= "v" and mode ~= "V" and mode ~= "\22" then
        return {
            active = false,
            range_known = false,
            reason = "no active visual selection; historical '< and '> marks are not used",
            source = "observed",
            basis = "vim.api.nvim_get_mode() and getpos('v')/getpos('.')",
        }
    end
    local anchor = vim.fn.getpos("v")
    local cursor = vim.fn.getpos(".")
    local first, last = anchor, cursor
    if first[2] > last[2] or (first[2] == last[2] and first[3] > last[3]) then
        first, last = last, first
    end
    local selection_mode = "charwise"
    if mode == "V" then
        selection_mode = "linewise"
    elseif mode == "\22" then
        selection_mode = "blockwise"
    end
    local start_line = first[2] - 1
    local end_line = last[2]
    local selection = {
        active = true,
        mode = mode,
        selection_mode = selection_mode,
        start_line = start_line,
        end_line = end_line,
        columns_known = true,
        source = "observed",
        basis = "vim.fn.getpos('v') and vim.fn.getpos('.') in the active visual mode",
    }
    if selection_mode == "linewise" then
        selection.start_col = 0
        selection.end_col = -1
    elseif selection_mode == "blockwise" then
        selection.columns_known = false
        selection.note = "blockwise columns are not a contiguous text range"
    else
        selection.start_col = first[3] - 1
        local line = vim.api.nvim_buf_get_lines(buf, last[2] - 1, last[2], false)[1] or ""
        local col_zero = math.max(0, math.min(last[3] - 1, #line))
        local byte = line:byte(col_zero + 1)
        local char_len = 1
        if byte ~= nil then
            if byte >= 0xF0 then
                char_len = 4
            elseif byte >= 0xE0 then
                char_len = 3
            elseif byte >= 0xC0 then
                char_len = 2
            end
        end
        selection.end_col = math.min(#line, col_zero + char_len)
    end
    return selection
end

local function diagnostics_counts()
    local counts = { ERROR = 0, WARN = 0, INFO = 0, HINT = 0 }
    local total = 0
    local names = { [1] = "ERROR", [2] = "WARN", [3] = "INFO", [4] = "HINT" }
    local ok_diag, list = pcall(vim.diagnostic.get)
    if ok_diag and type(list) == "table" then
        for _, diagnostic in ipairs(list) do
            local name = names[diagnostic.severity] or "UNKNOWN"
            counts[name] = (counts[name] or 0) + 1
            total = total + 1
        end
    end
    return counts, total, ok_diag and list or {}
end

local function signature(kind)
    if kind == "session" then
        local win = vim.api.nvim_get_current_win()
        local buf = vim.api.nvim_get_current_buf()
        local pos = vim.api.nvim_win_get_cursor(win)
        local mode = vim.api.nvim_get_mode().mode
        local visual = mode == "v" or mode == "V" or mode == "\22"
        local anchor = visual and vim.fn.getpos("v") or nil
        local cursor = visual and vim.fn.getpos(".") or nil
        return hash_text(encode({
            win = win,
            buf = buf,
            line = pos[1],
            col = pos[2],
            mode = mode,
            modified = vim.bo[buf].modified,
            changedtick = vim.api.nvim_buf_get_changedtick(buf),
            anchor = anchor,
            cursor = cursor,
        }))
    elseif kind == "buffers" then
        local records = {}
        for _, buf in ipairs(vim.api.nvim_list_bufs()) do
            if vim.api.nvim_buf_is_valid(buf) then
                local loaded = vim.api.nvim_buf_is_loaded(buf)
                local tick = 0
                local line_count = 0
                if loaded then
                    tick = vim.api.nvim_buf_get_changedtick(buf)
                    line_count = vim.api.nvim_buf_line_count(buf)
                end
                table.insert(records, {
                    id = buf,
                    name = vim.api.nvim_buf_get_name(buf),
                    loaded = loaded,
                    modified = vim.bo[buf].modified,
                    filetype = vim.bo[buf].filetype,
                    line_count = line_count,
                    changedtick = tick,
                })
            end
        end
        return hash_text(encode(records))
    elseif kind == "diagnostics" then
        local records = {}
        local ok_diag, list = pcall(vim.diagnostic.get)
        if ok_diag and type(list) == "table" then
            for _, diagnostic in ipairs(list) do
                table.insert(records, {
                    bufnr = diagnostic.bufnr or 0,
                    lnum = diagnostic.lnum or 0,
                    col = diagnostic.col or 0,
                    severity = diagnostic.severity or 0,
                    message = diagnostic.message or "",
                    source = diagnostic.source,
                    code = diagnostic.code,
                })
            end
        end
        return hash_text(encode(records))
    elseif kind == "quickfix" then
        local raw = vim.fn.getqflist({
            id = 0,
            title = 1,
            context = 1,
            size = 1,
            idx = 1,
            changedtick = 1,
        })
        return hash_text(encode({
            id = raw.id or 0,
            title = raw.title or "",
            context = raw.context or "",
            size = raw.size or 0,
            idx = raw.idx or 0,
            changedtick = raw.changedtick or 0,
        }))
    elseif kind == "selection" then
        local win = vim.api.nvim_get_current_win()
        local buf = vim.api.nvim_get_current_buf()
        local pos = vim.api.nvim_win_get_cursor(win)
        local mode = vim.api.nvim_get_mode().mode
        local visual = mode == "v" or mode == "V" or mode == "\22"
        return hash_text(encode({
            win = win,
            buf = buf,
            line = pos[1],
            col = pos[2],
            mode = mode,
            anchor = visual and vim.fn.getpos("v") or nil,
            cursor = visual and vim.fn.getpos(".") or nil,
        }))
    end
    return ""
end

local EVENT_KINDS = {
    CursorMoved = { "session", "selection" },
    CursorMovedI = { "session", "selection" },
    CursorMovedC = { "session", "selection" },
    ModeChanged = { "session", "selection" },
    WinEnter = { "session", "selection" },
    WinLeave = { "session", "selection" },
    WinNew = { "session", "selection" },
    WinClosed = { "session", "selection" },
    WinScrolled = { "session", "selection" },
    BufEnter = { "session", "selection", "buffers" },
    BufLeave = { "session", "selection", "buffers" },
    BufWinEnter = { "session", "selection", "buffers" },
    BufWinLeave = { "session", "selection", "buffers" },
    TextChanged = { "session", "buffers" },
    TextChangedI = { "session", "buffers" },
    BufAdd = { "buffers" },
    BufDelete = { "buffers" },
    BufWipeout = { "buffers" },
    BufUnload = { "buffers" },
    BufNew = { "buffers" },
    BufReadPost = { "buffers" },
    BufWritePost = { "buffers", "session", "selection" },
    BufFilePost = { "buffers" },
    BufModifiedSet = { "buffers", "session" },
    FileType = { "buffers" },
    DiagnosticChanged = { "diagnostics" },
    QuickFixCmdPost = { "quickfix" },
}

local function cleanup_channel(chan)
    local state = ensure_state()
    local cs = state.channels[chan]
    if cs == nil then
        return false
    end
    if cs.group ~= nil then
        pcall(vim.api.nvim_del_augroup_by_id, cs.group)
    end
    if cs.timer ~= nil then
        pcall(function()
            cs.timer:stop()
            cs.timer:close()
        end)
    end
    state.channels[chan] = nil
    return true
end

local function cleanup_invalid_channels()
    local state = ensure_state()
    local channels = {}
    for chan in pairs(state.channels) do
        table.insert(channels, chan)
    end
    for _, chan in ipairs(channels) do
        if not channel_valid(chan) then
            cleanup_channel(chan)
        end
    end
end

local function notify_kind(chan, cs, kind)
    if cs == nil or not cs.kinds[kind] then
        return
    end
    if not channel_valid(chan) then
        cleanup_channel(chan)
        return
    end
    local sig = signature(kind)
    if cs.last_notified[kind] == sig then
        return
    end
    cs.last_notified[kind] = sig
    local payload = encode({ channel = chan, kind = kind, signature = sig })
    local notify_ok = pcall(vim.rpcnotify, chan, "nvim_mcp_event", payload)
    if not notify_ok then
        cleanup_channel(chan)
    end
end

local function on_event(chan, event_name)
    local state = ensure_state()
    local cs = state.channels[chan]
    if cs == nil then
        return
    end
    if not channel_valid(chan) then
        cleanup_channel(chan)
        return
    end
    local kinds = EVENT_KINDS[event_name]
    if kinds == nil then
        return
    end
    for _, kind in ipairs(kinds) do
        notify_kind(chan, cs, kind)
    end
end

local function ensure_channel(chan)
    local state = ensure_state()
    local cs = state.channels[chan]
    if cs ~= nil then
        return cs
    end
    cs = {
        kinds = {},
        last_notified = {},
        group = nil,
        timer = nil,
    }
    local group = vim.api.nvim_create_augroup("NvimMcpEvents" .. tostring(chan), { clear = true })
    cs.group = group
    for event_name in pairs(EVENT_KINDS) do
        pcall(vim.api.nvim_create_autocmd, event_name, {
            group = group,
            callback = function()
                on_event(chan, event_name)
            end,
        })
    end
    local timer_ok, timer = pcall(uv.new_timer)
    if timer_ok and timer ~= nil then
        cs.timer = timer
        timer:start(1000, 1000, vim.schedule_wrap(function()
            if not channel_valid(chan) then
                cleanup_channel(chan)
            end
        end))
    end
    state.channels[chan] = cs
    return cs
end

local function read_session()
    local win = vim.api.nvim_get_current_win()
    local buf = vim.api.nvim_get_current_buf()
    local pos = vim.api.nvim_win_get_cursor(win)
    local name = vim.api.nvim_buf_get_name(buf)
    local counts, total = diagnostics_counts()
    local quickfix = vim.fn.getqflist({ id = 0, title = 1, size = 1, changedtick = 1 })
    local win_width = 0
    local win_height = 0
    pcall(function()
        win_width = vim.api.nvim_win_get_width(win)
        win_height = vim.api.nvim_win_get_height(win)
    end)
    return {
        connection_channel = request_channel(),
        buffer = {
            id = buf,
            name = name,
            path = name ~= "" and vim.fn.fnamemodify(name, ":p") or nil,
            modified = vim.bo[buf].modified,
            loaded = vim.api.nvim_buf_is_loaded(buf),
            changedtick = vim.api.nvim_buf_get_changedtick(buf),
            line_count = vim.api.nvim_buf_line_count(buf),
            filetype = vim.bo[buf].filetype,
        },
        window = {
            id = win,
            buffer_id = buf,
            cursor = { line = pos[1] - 1, column = pos[2] },
            width = win_width,
            height = win_height,
        },
        mode = vim.api.nvim_get_mode().mode,
        selection = active_selection(),
        diagnostics = { counts = counts, total = total },
        quickfix = {
            list_id = quickfix.id or 0,
            title = quickfix.title or "",
            size = quickfix.size or 0,
            changedtick = quickfix.changedtick or 0,
        },
        version = signature("session"),
        source = "observed",
        basis = "live window, buffer, cursor, mode, selection and diagnostic count APIs",
    }
end

local function read_buffers()
    local records = {}
    for _, buf in ipairs(vim.api.nvim_list_bufs()) do
        if vim.api.nvim_buf_is_valid(buf) then
            local name = vim.api.nvim_buf_get_name(buf)
            local loaded = vim.api.nvim_buf_is_loaded(buf)
            table.insert(records, {
                id = buf,
                name = name,
                path = name ~= "" and vim.fn.fnamemodify(name, ":p") or nil,
                loaded = loaded,
                modified = vim.bo[buf].modified,
                listed = vim.bo[buf].buflisted,
                filetype = vim.bo[buf].filetype,
                line_count = loaded and vim.api.nvim_buf_line_count(buf) or 0,
                changedtick = loaded and vim.api.nvim_buf_get_changedtick(buf) or 0,
            })
        end
    end
    return {
        buffers = records,
        count = #records,
        version = signature("buffers"),
        source = "observed",
        basis = "nvim_list_bufs() and buffer metadata",
    }
end

local function read_diagnostics()
    local counts, total, list = diagnostics_counts()
    local names = { [1] = "ERROR", [2] = "WARN", [3] = "INFO", [4] = "HINT" }
    local items = {}
    local truncated = false
    for index, diagnostic in ipairs(list) do
        if index > MAX_ITEMS then
            truncated = true
            break
        end
        local buf = diagnostic.bufnr or 0
        local path = nil
        if buf > 0 and vim.api.nvim_buf_is_valid(buf) then
            local name = vim.api.nvim_buf_get_name(buf)
            if name ~= "" then
                path = vim.fn.fnamemodify(name, ":p")
            end
        end
        local source = diagnostic.source
        if type(source) ~= "string" then
            source = nil
        end
        local code = diagnostic.code
        if type(code) ~= "string" and type(code) ~= "number" then
            code = nil
        end
        table.insert(items, {
            buffer_id = buf,
            path = path,
            line = diagnostic.lnum or 0,
            character = diagnostic.col or 0,
            end_line = diagnostic.end_lnum,
            end_character = diagnostic.end_col,
            severity = names[diagnostic.severity] or "UNKNOWN",
            message = utf8_truncate(tostring(diagnostic.message or ""), MAX_MESSAGE_BYTES),
            source = source,
            code = code,
        })
    end
    return {
        counts = counts,
        total = total,
        items = items,
        returned = #items,
        truncated = truncated,
        version = signature("diagnostics"),
        source = "observed",
        basis = "vim.diagnostic.get() across buffers",
    }
end

local function read_quickfix()
    local meta = vim.fn.getqflist({
        id = 0,
        title = 1,
        context = 1,
        size = 1,
        idx = 1,
        changedtick = 1,
    })
    local list_id = meta.id or 0
    local raw_items = {}
    if list_id ~= 0 then
        local items_raw = vim.fn.getqflist({ id = list_id, items = 1 })
        raw_items = items_raw.items or {}
    end
    local size = meta.size or #raw_items
    local items = {}
    local truncated = false
    for index, item in ipairs(raw_items) do
        if index > MAX_ITEMS then
            truncated = true
            break
        end
        local filename = ""
        local bufnr = item.bufnr or 0
        if bufnr > 0 and vim.fn.bufexists(bufnr) == 1 then
            filename = vim.fn.bufname(bufnr)
        end
        local lnum = item.lnum or 0
        local col = item.col or 0
        local vcol = item.vcol or 0
        local view = {
            index = index - 1,
            filename = filename,
            bufnr = bufnr,
            lnum = lnum,
            col = col,
            vcol = vcol,
            valid = item.valid ~= nil and item.valid ~= 0 or item.valid == nil,
            text = utf8_truncate(tostring(item.text or ""), MAX_MESSAGE_BYTES),
            type = item.type or "",
            nr = item.nr or 0,
            module = item.module or "",
        }
        if lnum > 0 then
            view.line = lnum - 1
        end
        if col > 0 and vcol == 0 then
            view.character = col - 1
        end
        table.insert(items, view)
    end
    return {
        list_id = list_id,
        changedtick = meta.changedtick or 0,
        title = meta.title or "",
        context = meta.context or "",
        current_index = meta.idx or 0,
        size = size,
        empty = size == 0,
        items = items,
        returned = #items,
        truncated = truncated,
        version = signature("quickfix"),
        source = "observed",
        basis = "getqflist() metadata and bounded items",
    }
end

local function read_selection()
    local win = vim.api.nvim_get_current_win()
    local buf = vim.api.nvim_get_current_buf()
    local pos = vim.api.nvim_win_get_cursor(win)
    return {
        buffer_id = buf,
        window_id = win,
        cursor = { line = pos[1] - 1, column = pos[2] },
        mode = vim.api.nvim_get_mode().mode,
        selection = active_selection(),
        version = signature("selection"),
        source = "observed",
        basis = "vim.api.nvim_get_mode() and getpos('v')/getpos('.') in the active visual mode",
    }
end

local VALID_KINDS = {
    session = true,
    buffers = true,
    diagnostics = true,
    quickfix = true,
    selection = true,
}

if params.op == "subscribe" then
    local kind = params.kind
    if type(kind) ~= "string" or not VALID_KINDS[kind] then
        return fail("invalid_params", "unknown resource kind: " .. tostring(kind))
    end
    local chan = request_channel()
    if chan == nil then
        return fail("invalid_channel", "channel parameter is required")
    end
    cleanup_invalid_channels()
    local cs = ensure_channel(chan)
    cs.kinds[kind] = true
    local sig = signature(kind)
    cs.last_notified[kind] = sig
    local subscribed = vim.tbl_keys(cs.kinds)
    table.sort(subscribed)
    return ok({
        channel = chan,
        kind = kind,
        signature = sig,
        subscribed = subscribed,
    })
elseif params.op == "poll" then
    local chan = request_channel()
    if chan == nil then
        return fail("invalid_channel", "channel parameter is required")
    end
    cleanup_invalid_channels()
    local state = ensure_state()
    local cs = state.channels[chan]
    local kinds = params.kinds
    if kinds == nil and cs ~= nil then
        kinds = vim.tbl_keys(cs.kinds)
    end
    local signatures = {}
    if type(kinds) == "table" then
        for _, kind in ipairs(kinds) do
            if VALID_KINDS[kind] then
                local sig = signature(kind)
                signatures[kind] = sig
                if cs ~= nil and cs.kinds[kind] then
                    cs.last_notified[kind] = sig
                end
            end
        end
    end
    local subscribed = {}
    if cs ~= nil then
        subscribed = vim.tbl_keys(cs.kinds)
        table.sort(subscribed)
    end
    return ok({
        channel = chan,
        signatures = signatures,
        subscribed = subscribed,
    })
elseif params.op == "unsubscribe" then
    local kind = params.kind
    if type(kind) ~= "string" or not VALID_KINDS[kind] then
        return fail("invalid_params", "unknown resource kind: " .. tostring(kind))
    end
    local chan = request_channel()
    if chan == nil then
        return ok({ kind = kind, remaining_kinds = 0, cleaned = false })
    end
    local state = ensure_state()
    local cs = state.channels[chan]
    if cs == nil then
        return ok({ kind = kind, remaining_kinds = 0, cleaned = false })
    end
    cs.kinds[kind] = nil
    cs.last_notified[kind] = nil
    local remaining = 0
    for _ in pairs(cs.kinds) do
        remaining = remaining + 1
    end
    local cleaned = false
    if remaining == 0 then
        cleaned = cleanup_channel(chan)
    end
    return ok({ kind = kind, remaining_kinds = remaining, cleaned = cleaned })
elseif params.op == "cleanup_channel" then
    local chan = request_channel()
    if chan == nil then
        return ok({ cleaned = false })
    end
    local cleaned = cleanup_channel(chan)
    cleanup_invalid_channels()
    return ok({ cleaned = cleaned })
elseif params.op == "read" then
    local kind = params.kind
    if type(kind) ~= "string" or not VALID_KINDS[kind] then
        return fail("invalid_params", "unknown resource kind: " .. tostring(kind))
    end
    local result
    if kind == "session" then
        result = read_session()
    elseif kind == "buffers" then
        result = read_buffers()
    elseif kind == "diagnostics" then
        result = read_diagnostics()
    elseif kind == "quickfix" then
        result = read_quickfix()
    else
        result = read_selection()
    end
    result.resource_kind = kind
    result.channel_id = request_channel()
    return ok(result)
end
return fail("invalid_params", "unknown op: " .. tostring(params.op))
