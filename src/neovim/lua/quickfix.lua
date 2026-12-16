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

local DEFAULT_LIMIT = 50
local MAX_LIMIT = 200

local function encode(value)
    return vim.json.encode(value)
end

local function ok(result)
    return encode({ ok = true, result = result })
end

local function fail(code, message, observed)
    return encode({
        ok = false,
        error = {
            code = code,
            message = message,
            observed = observed,
        },
    })
end

local function abspath(path)
    if path == nil or path == "" then
        return nil
    end
    return vim.fn.fnamemodify(path, ":p")
end

local function realpath(path)
    local abs = abspath(path)
    if abs == nil then
        return nil
    end
    local stat_ok, resolved = pcall(uv.fs_realpath, abs)
    if stat_ok and resolved ~= nil then
        return resolved
    end
    return abs
end

local function same_path(a, b)
    if a == nil or b == nil then
        return false
    end
    local abs_a = abspath(a)
    local abs_b = abspath(b)
    if abs_a == abs_b then
        return true
    end
    return realpath(abs_a) == realpath(abs_b)
end

local function find_buffer(path)
    local abs = abspath(path)
    local real = realpath(path)
    for _, buf in ipairs(vim.api.nvim_list_bufs()) do
        if vim.api.nvim_buf_is_valid(buf) then
            local name = vim.api.nvim_buf_get_name(buf)
            if name ~= "" then
                local buf_abs = abspath(name)
                if buf_abs == abs or realpath(buf_abs) == real then
                    return buf
                end
            end
        end
    end
    return nil
end

local function is_regular_file(path)
    local stat_ok, stat = pcall(uv.fs_stat, path)
    return stat_ok and stat ~= nil and stat.type == "file"
end

local function line_count_of(lines)
    if #lines == 0 then
        return 1, { "" }
    end
    return #lines, lines
end

local function validate_column(text, col, line_number)
    if col == nil then
        return nil
    end
    if type(col) ~= "number" or col % 1 ~= 0 then
        return "character must be an integer"
    end
    if col < 0 or col > #text then
        return ("character %d is outside line %d (0..%d bytes)"):format(col, line_number, #text)
    end
    if col < #text then
        local byte = text:byte(col + 1)
        if byte >= 0x80 and byte <= 0xBF then
            return ("character %d splits a multibyte character on line %d"):format(col, line_number)
        end
    end
    return nil
end

local function parse_cursor(cursor)
    if cursor == nil then
        return nil
    end
    if type(cursor) ~= "string" then
        return nil, "cursor must be a string returned by a previous call"
    end
    local kind, win, list_id, tick, offset =
        cursor:match("^(%a+):(%d+):(%d+):(%d+):(%d+)$")
    if kind == nil then
        return nil, "cursor is malformed"
    end
    return {
        kind = kind,
        window = tonumber(win),
        list_id = tonumber(list_id),
        changedtick = tonumber(tick),
        offset = tonumber(offset),
    }
end

local function make_cursor(kind, window, list_id, tick, offset)
    return ("%s:%d:%d:%d:%d"):format(kind, window, list_id, tick, offset)
end

local function severity_to_type(severity)
    if severity == nil then
        return nil
    end
    if type(severity) ~= "string" then
        return nil, "severity must be a string"
    end
    local lower = severity:lower()
    local mapping = {
        e = "E",
        error = "E",
        w = "W",
        warning = "W",
        warn = "W",
        i = "I",
        info = "I",
        information = "I",
        n = "N",
        note = "N",
        hint = "N",
    }
    local mapped = mapping[lower]
    if mapped == nil then
        return nil, "unknown severity: " .. severity
    end
    return mapped
end

local function item_view(item, index)
    local filename = ""
    if item.bufnr ~= nil and item.bufnr > 0 and vim.fn.bufexists(item.bufnr) == 1 then
        filename = vim.fn.bufname(item.bufnr)
    end
    if filename == "" and item.filename ~= nil then
        filename = item.filename
    end
    local lnum = item.lnum or 0
    local col = item.col or 0
    local vcol = item.vcol or 0
    local end_lnum = item.end_lnum or 0
    local end_col = item.end_col or 0
    local valid_raw = (item.valid ~= nil and item.valid ~= 0) or item.valid == nil
    local jumpable = valid_raw and lnum > 0 and filename ~= "" and vcol == 0
    local invalid_reason = nil
    if not valid_raw then
        invalid_reason = "invalid_entry"
    elseif lnum <= 0 then
        invalid_reason = "missing_position"
    elseif filename == "" then
        invalid_reason = "missing_file"
    elseif vcol ~= 0 then
        invalid_reason = "virtual_column"
    end
    local result = {
        index = index,
        filename = filename,
        bufnr = item.bufnr or 0,
        lnum = lnum,
        col = col,
        vcol = vcol,
        end_lnum = end_lnum,
        end_col = end_col,
        valid = valid_raw,
        jumpable = jumpable,
        invalid_reason = invalid_reason,
        text = item.text or "",
        type = item.type or "",
        nr = item.nr or 0,
        module = item.module or "",
        pattern = item.pattern or "",
        user_data = item.user_data,
    }
    -- Zero-based line and UTF-8 byte column, only when the native value is
    -- unambiguous. Virtual columns retain their native col/vcol values and
    -- are never converted or auto-jumped.
    if lnum > 0 then
        result.line = lnum - 1
    end
    if col > 0 and vcol == 0 then
        result.character = col - 1
    end
    if end_lnum > 0 then
        result.end_line = end_lnum - 1
    end
    if end_col > 0 and vcol == 0 then
        result.end_character = end_col - 1
    end
    return result
end

local function get_list(params)
    local list_type = params.list_type or "quickfix"
    if list_type ~= "quickfix" and list_type ~= "location" then
        return fail("invalid_params", "list_type must be 'quickfix' or 'location'")
    end
    local win = nil
    if list_type == "location" then
        win = params.window
        if win == nil or win == 0 then
            win = vim.api.nvim_get_current_win()
        end
        if not vim.api.nvim_win_is_valid(win) then
            return fail("invalid_window", ("window %s is not valid"):format(tostring(win)))
        end
    end
    local limit = params.limit or DEFAULT_LIMIT
    if type(limit) ~= "number" or limit % 1 ~= 0 or limit < 1 or limit > MAX_LIMIT then
        return fail("invalid_params", ("limit must be an integer between 1 and %d"):format(MAX_LIMIT))
    end
    local parsed_cursor, cursor_error = parse_cursor(params.cursor)
    if cursor_error ~= nil then
        return fail("invalid_params", cursor_error)
    end
    local requested_id = params.list_id or 0
    if type(requested_id) ~= "number" or requested_id < 0 or requested_id % 1 ~= 0 then
        return fail("invalid_params", "list_id must be a non-negative integer")
    end
    local opts = {
        id = requested_id,
        title = 1,
        context = 1,
        size = 1,
        idx = 1,
        changedtick = 1,
    }
    local raw
    local items_raw
    if list_type == "quickfix" then
        raw = vim.fn.getqflist(opts)
    else
        raw = vim.fn.getloclist(win, opts)
    end
    local list_id = raw.id or 0
    local tick = raw.changedtick or 0
    if requested_id ~= 0 and list_id ~= requested_id then
        return fail("list_not_found", ("quickfix list %d was not found"):format(requested_id))
    end
    -- Requesting idx together with items makes getqflist return only items up
    -- to the current index, so the item list is read in a separate call.
    if list_id ~= 0 then
        if list_type == "quickfix" then
            items_raw = vim.fn.getqflist({ id = list_id, items = 1 })
        else
            items_raw = vim.fn.getloclist(win, { id = list_id, items = 1 })
        end
    end
    local kind = list_type == "quickfix" and "qf" or "loc"
    local cursor_window = list_type == "location" and win or 0
    local offset = 0
    if parsed_cursor ~= nil then
        if parsed_cursor.kind ~= kind then
            return fail("list_changed", "cursor belongs to a different list type", {
                expected = parsed_cursor,
                observed = { kind = kind, list_id = list_id, changedtick = tick },
            })
        end
        if list_type == "location" and parsed_cursor.window ~= cursor_window then
            return fail("window_changed", "cursor belongs to a different window", {
                expected = parsed_cursor,
                observed = { window = cursor_window },
            })
        end
        if parsed_cursor.list_id ~= list_id or parsed_cursor.changedtick ~= tick then
            return fail("list_changed", "quickfix list changed while paging", {
                expected = parsed_cursor,
                observed = { list_id = list_id, changedtick = tick },
            })
        end
        offset = parsed_cursor.offset
    end
    local items = (items_raw and items_raw.items) or {}
    local size = raw.size or #items
    if offset < 0 or offset > size then
        return fail("invalid_params", "cursor offset is outside the list")
    end
    local page = {}
    local invalid_entries = {}
    local invalid_count = 0
    local last = math.min(size, offset + limit)
    for index = offset + 1, last do
        local item = items[index]
        if item ~= nil then
            local viewed = item_view(item, index - 1)
            table.insert(page, viewed)
            if not viewed.jumpable then
                invalid_count = invalid_count + 1
                table.insert(invalid_entries, {
                    index = index - 1,
                    reason = viewed.invalid_reason or "not_jumpable",
                })
            end
        end
    end
    local next_cursor = nil
    if last < size then
        next_cursor = make_cursor(kind, cursor_window, list_id, tick, last)
    end
    return ok({
        list_type = list_type,
        list_id = list_id,
        changedtick = tick,
        title = raw.title or "",
        context = raw.context or "",
        current_index = raw.idx or 0,
        size = size,
        empty = size == 0,
        window = list_type == "location" and win or nil,
        offset = offset,
        limit = limit,
        returned = #page,
        items = page,
        invalid_entries = invalid_entries,
        invalid_count = invalid_count,
        next_cursor = next_cursor,
    })
end

local function resolve_finding(document, expected, index)
    local path = document.path or document.filename
    if type(path) ~= "string" or path == "" then
        return nil, "missing path"
    end
    local abs = abspath(path)
    local buf = find_buffer(abs)
    local lines
    local actual_path
    local tick = nil
    local loaded = false
    if buf ~= nil then
        if not vim.api.nvim_buf_is_loaded(buf) then
            vim.fn.bufload(buf)
        end
        if not vim.api.nvim_buf_is_valid(buf) or not vim.api.nvim_buf_is_loaded(buf) then
            return nil, "target buffer is no longer valid"
        end
        loaded = true
        actual_path = vim.api.nvim_buf_get_name(buf)
        if actual_path == "" then
            actual_path = abs
        end
        lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
        tick = vim.api.nvim_buf_get_changedtick(buf)
    else
        if not is_regular_file(abs) then
            return nil, "file not found or not a regular file: " .. abs
        end
        local read_ok, disk_lines = pcall(vim.fn.readfile, abs)
        if not read_ok then
            return nil, "cannot read file: " .. tostring(disk_lines)
        end
        actual_path = realpath(abs)
        lines = disk_lines
    end
    local line_count, normalized_lines = line_count_of(lines)
    if expected ~= nil then
        if expected.buffer_id ~= nil then
            if buf == nil or buf ~= expected.buffer_id then
                return nil, "context_changed: target buffer changed"
            end
        end
        if expected.path ~= nil then
            if not same_path(actual_path, expected.path) then
                return nil, "context_changed: document path changed: " .. actual_path
            end
        end
        if expected.changedtick ~= nil then
            if not loaded then
                return nil, "context_changed: document is no longer loaded"
            end
            if tick ~= expected.changedtick then
                return nil, "context_changed: document changed since it was read"
            end
        end
    end
    local line = document.line
    if type(line) ~= "number" or line % 1 ~= 0 then
        return nil, "line must be an integer"
    end
    if line < 0 or line >= line_count then
        return nil, ("line %d is outside the document (0..%d)"):format(line, line_count - 1)
    end
    local text = normalized_lines[line + 1] or ""
    local character = document.character
    local char_error = validate_column(text, character, line)
    if char_error ~= nil then
        return nil, char_error
    end
    local end_line = document.end_line
    local end_character = document.end_character
    if end_line ~= nil then
        if type(end_line) ~= "number" or end_line % 1 ~= 0 then
            return nil, "end_line must be an integer"
        end
        if end_line < line or end_line > line_count then
            return nil, ("end_line %d is outside the document"):format(end_line)
        end
        local end_text = ""
        if end_line < line_count then
            end_text = normalized_lines[end_line + 1] or ""
        end
        if end_character ~= nil then
            local end_error = validate_column(end_text, end_character, end_line)
            if end_error ~= nil then
                return nil, "end_character: " .. end_error
            end
            if end_line == line and character ~= nil and end_character < character then
                return nil, "end_character must not precede character"
            end
        end
    elseif end_character ~= nil then
        return nil, "end_character requires end_line"
    end
    return {
        index = index,
        buf = buf,
        filename = actual_path,
        line_count = line_count,
        line = line,
        character = character,
        end_line = end_line,
        end_character = end_character,
    }
end

local function publish_findings(params)
    local target = params.target or "quickfix"
    if target ~= "quickfix" and target ~= "location" then
        return fail("invalid_params", "target must be 'quickfix' or 'location'")
    end
    local win = nil
    if target == "location" then
        win = params.window
        if win == nil or win == 0 then
            win = vim.api.nvim_get_current_win()
        end
        if not vim.api.nvim_win_is_valid(win) then
            return fail("invalid_window", ("window %s is not valid"):format(tostring(win)))
        end
    end
    local findings = params.findings
    if type(findings) ~= "table" then
        return fail("invalid_params", "findings must be an array")
    end
    if #findings == 0 then
        return fail("invalid_params", "findings must not be empty")
    end
    local built = {}
    for index, finding in ipairs(findings) do
        if type(finding) ~= "table" then
            return fail("invalid_finding", "finding must be an object", { index = index - 1 })
        end
        if type(finding.message) ~= "string" or finding.message == "" then
            return fail("invalid_finding", "finding message must be a non-empty string", {
                index = index - 1,
                field = "message",
            })
        end
        local resolved, err = resolve_finding(finding.document or {}, finding.expected, index)
        if resolved == nil then
            return fail("invalid_finding", err, {
                index = index - 1,
                field = "document",
                path = (finding.document or {}).path,
            })
        end
        local severity_type, severity_err = severity_to_type(finding.severity)
        if severity_err ~= nil then
            return fail("invalid_finding", severity_err, {
                index = index - 1,
                field = "severity",
            })
        end
        local item = {
            filename = resolved.filename,
            lnum = resolved.line + 1,
            col = resolved.character ~= nil and (resolved.character + 1) or 0,
            text = finding.message,
            type = severity_type or "",
            nr = finding.nr or 0,
        }
        if finding.module ~= nil then
            if type(finding.module) ~= "string" then
                return fail("invalid_finding", "module must be a string", {
                    index = index - 1,
                    field = "module",
                })
            end
            item.module = finding.module
        end
        if resolved.end_line ~= nil then
            item.end_lnum = resolved.end_line + 1
            item.end_col = resolved.end_character ~= nil and (resolved.end_character + 1) or 0
        end
        if finding.user_data ~= nil then
            item.user_data = finding.user_data
        end
        built[#built + 1] = item
    end

    local source = params.source or "nvim-mcp"
    local title = params.title
    if title == nil or title == "" then
        title = source .. " findings"
    end
    local previous
    if target == "quickfix" then
        local raw = vim.fn.getqflist({ id = 0, title = 1, size = 1, changedtick = 1 })
        previous = {
            list_id = raw.id or 0,
            title = raw.title or "",
            size = raw.size or 0,
            changedtick = raw.changedtick or 0,
        }
        vim.fn.setqflist({}, " ", {
            title = title,
            context = source,
            items = built,
        })
    else
        local raw = vim.fn.getloclist(win, { id = 0, title = 1, size = 1, changedtick = 1 })
        previous = {
            list_id = raw.id or 0,
            title = raw.title or "",
            size = raw.size or 0,
            changedtick = raw.changedtick or 0,
        }
        vim.fn.setloclist(win, {}, " ", {
            title = title,
            context = source,
            items = built,
        })
    end
    local current
    if target == "quickfix" then
        current = vim.fn.getqflist({ id = 0, title = 1, size = 1, idx = 1, changedtick = 1, context = 1 })
    else
        current = vim.fn.getloclist(win, { id = 0, title = 1, size = 1, idx = 1, changedtick = 1, context = 1 })
    end
    return ok({
        target = target,
        window = target == "location" and win or nil,
        list_id = current.id or 0,
        changedtick = current.changedtick or 0,
        title = current.title or title,
        source = current.context or source,
        size = current.size or #built,
        current_index = current.idx or 0,
        previous = previous,
        opened_window = false,
        history_warning = "publishing replaces the current list; the previous list stays in native history subject to Neovim's history capacity",
    })
end

if params.op == "get" then
    return get_list(params)
elseif params.op == "publish" then
    return publish_findings(params)
end
return fail("invalid_params", "unknown op: " .. tostring(params.op))
