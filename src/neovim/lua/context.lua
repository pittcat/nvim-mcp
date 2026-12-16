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

local DEFAULT_MAX_LINES = 80
local MAX_LINES = 400
local DEFAULT_MAX_BYTES = 16 * 1024
local MAX_BYTES = 64 * 1024
local MAX_SCOPE_CHAIN = 32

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

local function context_fail(message, observed)
    return fail("context_changed", message, observed)
end

local function abspath(path)
    if path == nil or path == "" then
        return nil
    end
    return vim.fn.fnamemodify(path, ":p")
end

local function same_path(a, b)
    if a == nil or b == nil then
        return false
    end
    return abspath(a) == abspath(b)
end

local function utf8_char_length(byte)
    if byte == nil then
        return 1
    end
    if byte < 0x80 then
        return 1
    elseif byte < 0xE0 then
        return 2
    elseif byte < 0xF0 then
        return 3
    else
        return 4
    end
end

local function utf8_truncate(text, max_bytes)
    if #text <= max_bytes then
        return text, false
    end
    local limit = max_bytes
    while limit > 0 do
        local next_byte = text:byte(limit + 1)
        if next_byte == nil or next_byte < 0x80 or next_byte > 0xBF then
            break
        end
        limit = limit - 1
    end
    return text:sub(1, limit), true
end

local function byte_length_at(text, byte_offset)
    byte_offset = math.max(0, math.min(byte_offset, #text))
    if byte_offset >= #text then
        return #text - byte_offset
    end
    local byte = text:byte(byte_offset + 1)
    return utf8_char_length(byte)
end

local function clamp_column(text, col)
    if col == nil or col < 0 then
        return 0
    end
    return math.min(col, #text)
end

local function buffer_for_request()
    local requested = params.buffer
    if requested == nil or requested == 0 then
        return vim.api.nvim_get_current_buf()
    end
    if type(requested) ~= "number" or requested % 1 ~= 0 then
        return nil, "buffer must be an integer"
    end
    return requested
end

local buf, buf_error = buffer_for_request()
if buf == nil then
    return fail("invalid_params", buf_error)
end
if not vim.api.nvim_buf_is_valid(buf) then
    return fail("invalid_buffer", ("buffer %d is not valid"):format(buf))
end
if not vim.api.nvim_buf_is_loaded(buf) then
    return fail("invalid_buffer", ("buffer %d is not loaded"):format(buf))
end

local name = vim.api.nvim_buf_get_name(buf)
local path = abspath(name)
local tick = vim.api.nvim_buf_get_changedtick(buf)
local modified = vim.bo[buf].modified
local expected = params.expected
if expected ~= nil then
    local observed = { buffer_id = buf, path = path, changedtick = tick }
    if expected.buffer_id ~= nil and expected.buffer_id ~= buf then
        return context_fail("target buffer changed", observed)
    end
    if expected.path ~= nil and (path == nil or not same_path(path, expected.path)) then
        return context_fail("document path changed", observed)
    end
    if expected.changedtick ~= nil and expected.changedtick ~= tick then
        return context_fail("document changed since it was read", observed)
    end
end

local include_text = params.include_text == true
local max_lines = params.max_lines or DEFAULT_MAX_LINES
if type(max_lines) ~= "number" or max_lines % 1 ~= 0 or max_lines < 1 or max_lines > MAX_LINES then
    return fail("invalid_params", ("max_lines must be an integer between 1 and %d"):format(MAX_LINES))
end
local max_bytes = params.max_bytes or DEFAULT_MAX_BYTES
if type(max_bytes) ~= "number" or max_bytes % 1 ~= 0 or max_bytes < 1 or max_bytes > MAX_BYTES then
    return fail("invalid_params", ("max_bytes must be an integer between 1 and %d"):format(MAX_BYTES))
end

local warnings = {}
local current_win = vim.api.nvim_get_current_win()
local current_buf = vim.api.nvim_get_current_buf()
local cursor_line, cursor_col, cursor_win, cursor_shown, cursor_mode
if buf == current_buf then
    cursor_win = current_win
    cursor_shown = true
    local pos = vim.api.nvim_win_get_cursor(current_win)
    cursor_line = pos[1] - 1
    cursor_col = pos[2]
    local mode_info = vim.api.nvim_get_mode()
    cursor_mode = mode_info.mode
else
    cursor_shown = false
    cursor_win = nil
    cursor_mode = "n"
    for _, win in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
        if vim.api.nvim_win_get_buf(win) == buf then
            cursor_win = win
            cursor_shown = true
            local pos = vim.api.nvim_win_get_cursor(win)
            cursor_line = pos[1] - 1
            cursor_col = pos[2]
            break
        end
    end
    if cursor_line == nil then
        cursor_line = 0
        cursor_col = 0
    end
end

local selection
local active_selection_text = nil
local active_selection_lines = nil
if buf == current_buf and (cursor_mode == "v" or cursor_mode == "V" or cursor_mode == "\22") then
    local anchor = vim.fn.getpos("v")
    local cursor = vim.fn.getpos(".")
    local first, last = anchor, cursor
    if first[2] > last[2] or (first[2] == last[2] and first[3] > last[3]) then
        first, last = last, first
    end
    local selection_mode = "charwise"
    if cursor_mode == "V" then
        selection_mode = "linewise"
    elseif cursor_mode == "\22" then
        selection_mode = "blockwise"
    end
    local start_line = first[2] - 1
    local end_line = last[2]
    local start_col
    local end_col
    local columns_known = true
    if selection_mode == "linewise" then
        start_col = 0
        end_col = -1
    elseif selection_mode == "blockwise" then
        columns_known = false
    else
        start_col = first[3] - 1
        local line = vim.api.nvim_buf_get_lines(buf, last[2] - 1, last[2], false)[1] or ""
        local last_col_zero = clamp_column(line, last[3] - 1)
        local char_len = byte_length_at(line, last_col_zero)
        end_col = clamp_column(line, last_col_zero + char_len)
    end
    selection = {
        active = true,
        mode = cursor_mode,
        selection_mode = selection_mode,
        start_line = start_line,
        end_line = end_line,
        columns_known = columns_known,
        source = "observed",
        basis = "vim.fn.getpos('v') and vim.fn.getpos('.') in the active visual mode",
    }
    if columns_known then
        selection.start_col = start_col
        selection.end_col = end_col
    else
        selection.note = "blockwise columns are not a contiguous text range"
    end
    if include_text then
        local region_ok, region = pcall(vim.fn.getregion, anchor, cursor, { type = cursor_mode })
        if region_ok and type(region) == "table" then
            if selection_mode == "blockwise" then
                active_selection_lines = region
            else
                active_selection_text = table.concat(region, "\n")
            end
        elseif region_ok and type(region) == "string" then
            if selection_mode == "blockwise" then
                active_selection_lines = vim.split(region, "\n", { plain = true })
            else
                active_selection_text = region
            end
        else
            table.insert(warnings, "the active selection text could not be read")
        end
    end
else
    selection = {
        active = false,
        range_known = false,
        reason = "no active visual selection; historical '< and '> marks are not used",
    }
end

local line_count = vim.api.nvim_buf_line_count(buf)

local diagnostics = { counts = { ERROR = 0, WARN = 0, INFO = 0, HINT = 0 }, total = 0 }
do
    local diag_ok, list = pcall(vim.diagnostic.get, buf)
    if diag_ok and type(list) == "table" then
        local names = { [1] = "ERROR", [2] = "WARN", [3] = "INFO", [4] = "HINT" }
        for _, diagnostic in ipairs(list) do
            local severity = names[diagnostic.severity] or "UNKNOWN"
            diagnostics.counts[severity] = (diagnostics.counts[severity] or 0) + 1
            diagnostics.total = diagnostics.total + 1
        end
        diagnostics.source = "observed"
        diagnostics.basis = "vim.diagnostic.get(buffer)"
    else
        diagnostics.source = "unknown"
        diagnostics.basis = "vim.diagnostic.get failed: " .. tostring(list)
        diagnostics.error = tostring(list)
        table.insert(warnings, "diagnostics could not be read")
    end
end

local function existing_parser(buffer)
    local parser_ok, highlighter = pcall(function()
        return vim.treesitter.highlighter.active[buffer]
    end)
    if parser_ok and type(highlighter) == "table" then
        return highlighter.tree or highlighter._parser
    end
    return nil
end

local function node_name(node, buffer)
    local fields_ok, fields = pcall(function()
        return node:field("name")
    end)
    if not fields_ok or type(fields) ~= "table" or fields[1] == nil then
        return nil
    end
    local text_ok, text = pcall(vim.treesitter.get_node_text, fields[1], buffer)
    if not text_ok or type(text) ~= "string" then
        return nil
    end
    local first_line = vim.split(text, "\n", { plain = true })[1] or text
    local truncated, _ = utf8_truncate(first_line, 120)
    return truncated
end

local scope = {
    available = false,
    source = "unknown",
    basis = "no treesitter parser is attached to the buffer; the read-only probe never creates one",
}
do
    local parser = existing_parser(buf)
    if parser ~= nil then
        local language_ok, language = pcall(function()
            return parser:lang()
        end)
        local parse_ok, parse_err = pcall(function()
            parser:parse()
        end)
        local tree
        local tree_ok = false
        if parse_ok then
            tree_ok, tree = pcall(function()
                local trees = parser:parse()
                return trees and trees[1]
            end)
        end
        if tree_ok and tree ~= nil then
            local row = cursor_line or 0
            local col = cursor_col or 0
            if selection.active then
                row = selection.start_line
                if selection.columns_known and type(selection.start_col) == "number" then
                    col = selection.start_col
                else
                    col = 0
                end
            end
            local node_ok, node = pcall(function()
                return tree:root():descendant_for_range(row, col, row, col)
            end)
            if node_ok and node ~= nil then
                local chain = {}
                local truncated = false
                local depth = 0
                while node ~= nil do
                    if node:named() then
                        if depth >= MAX_SCOPE_CHAIN then
                            truncated = true
                            break
                        end
                        local start_row, start_col, end_row, end_col = node:range()
                        table.insert(chain, {
                            type = node:type(),
                            name = node_name(node, buf),
                            named = true,
                            range = {
                                start_row = start_row,
                                start_col = start_col,
                                end_row = end_row,
                                end_col = end_col,
                            },
                        })
                        depth = depth + 1
                    end
                    local parent_ok, parent = pcall(function()
                        return node:parent()
                    end)
                    if not parent_ok then
                        break
                    end
                    node = parent
                end
                scope = {
                    available = true,
                    language = language_ok and language or nil,
                    chain = chain,
                    truncated = truncated,
                    source = "observed",
                    basis = "attached treesitter parser ancestors at the cursor or selection start; never creates a parser",
                }
                if truncated then
                    table.insert(warnings, ("scope chain limited to %d ancestors"):format(MAX_SCOPE_CHAIN))
                end
            else
                scope = {
                    available = false,
                    language = language_ok and language or nil,
                    source = "observed",
                    basis = "no treesitter node at the requested position: " .. tostring(node),
                }
            end
        else
            scope = {
                available = false,
                language = language_ok and language or nil,
                source = "unknown",
                basis = "attached parser could not parse the buffer: " .. tostring(parse_err or tree),
            }
        end
    end
end

local text_result
if not include_text then
    text_result = {
        included = false,
        basis = "pass include_text=true for a bounded text excerpt",
    }
elseif selection.active and not selection.columns_known then
    local block = active_selection_lines or {}
    local kept = {}
    local remaining_bytes = max_bytes
    local truncated_lines = false
    local truncated_bytes = false
    for index, line in ipairs(block) do
        if index > max_lines then
            truncated_lines = true
            break
        end
        local piece, cut = utf8_truncate(line, math.max(remaining_bytes, 0))
        if cut then
            truncated_bytes = true
        end
        table.insert(kept, piece)
        remaining_bytes = remaining_bytes - #piece - 1
        if remaining_bytes <= 0 then
            if index < #block then
                truncated_bytes = true
            end
            break
        end
    end
    if truncated_lines then
        table.insert(warnings, ("text limited to %d line(s)"):format(max_lines))
    end
    if truncated_bytes then
        table.insert(warnings, "the blockwise selection text was truncated to the requested limits")
    end
    text_result = {
        included = true,
        contiguous = false,
        source = "selection",
        selection_mode = "blockwise",
        lines = kept,
        line_count = #kept,
        truncated = truncated_lines or truncated_bytes,
        truncated_lines = truncated_lines,
        truncated_bytes = truncated_bytes,
        limits = { max_lines = max_lines, max_bytes = max_bytes },
        basis = "blockwise selection returned as separate lines, never joined as contiguous text",
    }
else
    local truncated_lines = false
    local truncated_bytes = false
    local source_range = "buffer"
    local start_line = 0
    local end_line = line_count
    local selected_mode = nil
    local lines = {}
    if selection.active then
        source_range = "selection"
        selected_mode = selection.selection_mode
        start_line = selection.start_line
        end_line = math.min(selection.end_line, line_count)
    else
        end_line = math.min(line_count, max_lines)
        if end_line < line_count then
            truncated_lines = true
        end
    end
    if selection.active then
        local total_selected = math.max(0, end_line - start_line)
        if total_selected > max_lines then
            end_line = start_line + max_lines
            truncated_lines = true
        end
    end
    lines = vim.api.nvim_buf_get_lines(buf, start_line, end_line, false)
    local text
    if selection.active and selected_mode == "charwise" then
        if #lines == 1 then
            local line = lines[1] or ""
            local from = math.min(selection.start_col + 1, #line + 1)
            local to = math.min(math.max(selection.end_col, selection.start_col), #line)
            text = line:sub(from, to)
        elseif #lines > 1 then
            local pieces = {}
            local first = lines[1] or ""
            table.insert(pieces, first:sub(math.min(selection.start_col + 1, #first + 1)))
            for index = 2, #lines - 1 do
                table.insert(pieces, lines[index])
            end
            local last = lines[#lines] or ""
            table.insert(pieces, last:sub(1, math.max(0, math.min(selection.end_col, #last))))
            text = table.concat(pieces, "\n")
        else
            text = ""
        end
    else
        text = table.concat(lines, "\n")
    end
    local piece, cut = utf8_truncate(text, max_bytes)
    if cut then
        truncated_bytes = true
    end
    if truncated_lines then
        table.insert(warnings, ("text limited to %d line(s)"):format(max_lines))
    end
    if truncated_bytes then
        table.insert(warnings, "text was truncated to max_bytes at a UTF-8 boundary")
    end
    text_result = {
        included = true,
        contiguous = true,
        source = source_range,
        selection_mode = selected_mode,
        start_line = start_line,
        end_line = end_line,
        text = piece,
        returned_lines = #lines,
        truncated = truncated_lines or truncated_bytes,
        truncated_lines = truncated_lines,
        truncated_bytes = truncated_bytes,
        limits = { max_lines = max_lines, max_bytes = max_bytes },
        basis = selection.active and "bounded live selection text" or "bounded live buffer text",
    }
end

local expected_table = {
    buffer_id = buf,
    changedtick = tick,
}
if path ~= nil then
    expected_table.path = path
end
local result = {
    buffer = {
        id = buf,
        path = path,
        name = name,
        filetype = vim.bo[buf].filetype,
        modified = modified,
        changedtick = tick,
        line_count = line_count,
        loaded = true,
    },
    version = {
        buffer_id = buf,
        changedtick = tick,
        modified = modified,
        path = path,
    },
    expected = expected_table,
    cursor = {
        window_id = cursor_win,
        buffer_id = buf,
        line = cursor_line,
        column = cursor_col,
        mode = cursor_mode,
        shown = cursor_shown,
    },
    selection = selection,
    diagnostics = diagnostics,
    scope = scope,
    text = text_result,
    warnings = warnings,
    source = "observed",
    basis = "single target-side snapshot from live buffer, selection, diagnostics and attached parser APIs",
}
return ok(result)
