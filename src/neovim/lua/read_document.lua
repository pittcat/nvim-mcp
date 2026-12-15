local params_raw = ...
local params = vim.json.decode(params_raw)

local start_line = params.start_line
local end_line = params.end_line

local function fail(prefix, message)
    return vim.json.encode({ err_msg = prefix .. ": " .. message })
end

-- Buffer 0 means the current buffer. Resolve it before the expectation check
-- so a caller can verify the actual buffer that will be read.
if params.buffer_id == 0 then
    params.buffer_id = vim.api.nvim_get_current_buf()
end

-- Verify the caller's expectation in this same target-side call, so the read
-- can never observe a different buffer or an edited buffer than expected.
if params.expected ~= nil then
    local function context_fail(msg, observed)
        local suffix = ""
        if observed ~= nil then
            suffix = " (" .. vim.json.encode(observed) .. ")"
        end
        return fail("context_changed", msg .. suffix)
    end
    local buf
    if params.expected.buffer_id ~= nil then
        if params.buffer_id ~= nil and params.buffer_id ~= params.expected.buffer_id then
            return context_fail("target buffer changed", { buffer_id = params.buffer_id })
        end
        if not vim.api.nvim_buf_is_valid(params.expected.buffer_id) then
            return context_fail("document buffer is no longer valid", { buffer_id = params.expected.buffer_id })
        end
        buf = params.expected.buffer_id
    else
        buf = params.buffer_id
    end
    if buf == nil and (params.expected.path ~= nil or params.file_path ~= nil) then
        local wanted = vim.fn.fnamemodify(params.expected.path or params.file_path, ":p")
        for _, candidate in ipairs(vim.api.nvim_list_bufs()) do
            if vim.api.nvim_buf_is_valid(candidate) then
                local name = vim.api.nvim_buf_get_name(candidate)
                if name ~= "" and vim.fn.fnamemodify(name, ":p") == wanted then
                    buf = candidate
                    break
                end
            end
        end
        if buf == nil then
            return context_fail("document is no longer loaded", { path = wanted })
        end
    end
    if buf ~= nil then
        if not vim.api.nvim_buf_is_valid(buf) then
            return context_fail("document buffer is no longer valid", { buffer_id = buf })
        end
        local actual = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(buf), ":p")
        for _, want in ipairs({ params.expected.path, params.file_path }) do
            if want ~= nil and actual ~= vim.fn.fnamemodify(want, ":p") then
                return context_fail("document path changed", { path = actual })
            end
        end
        if params.expected.changedtick ~= nil then
            local tick = vim.api.nvim_buf_get_changedtick(buf)
            if tick ~= params.expected.changedtick then
                return context_fail("document changed since it was read", { changedtick = tick })
            end
        end
        -- The verified buffer is now the read source.
        params.buffer_id = buf
        params.file_path = nil
    end
end

-- All documents use the same 0-based half-open line range: start is
-- inclusive, end is exclusive, and end == -1 resolves to the line count.
-- Empty ranges within the document are valid and return empty text.
local function validate_range(start_value, end_value, line_count)
    local function range_message(reason)
        return string.format(
            "invalid range [%d, %d) for document with %d line(s): %s",
            start_value,
            end_value,
            line_count,
            reason
        )
    end
    if start_value < 0 then
        return nil, nil, range_message("start must be >= 0")
    end
    if end_value < -1 then
        return nil, nil, range_message("end must be >= -1")
    end
    local resolved_end = end_value
    if resolved_end == -1 then
        resolved_end = line_count
    end
    if start_value > line_count or resolved_end > line_count then
        return nil, nil, range_message("range exceeds the document")
    end
    if start_value > resolved_end then
        return nil, nil, range_message("start must not exceed end")
    end
    return start_value, resolved_end, nil
end

if params.buffer_id ~= nil then
    local buf = params.buffer_id
    if not vim.api.nvim_buf_is_valid(buf) then
        return fail("invalid_buffer", string.format("invalid buffer id: %d", buf))
    end
    if not vim.api.nvim_buf_is_loaded(buf) then
        return fail("invalid_buffer", string.format("buffer %d is not loaded", buf))
    end
    local line_count = vim.api.nvim_buf_line_count(buf)
    local first, last, range_error = validate_range(start_line, end_line, line_count)
    if range_error ~= nil then
        return fail("invalid_params", range_error)
    end
    local lines = vim.api.nvim_buf_get_lines(buf, first, last, false)
    return vim.json.encode({ result = table.concat(lines, "\n") })
else
    local ok, lines = pcall(vim.fn.readfile, params.file_path)
    if not ok then
        return fail(
            "invalid_params",
            string.format("cannot read file %s: %s", tostring(params.file_path), tostring(lines))
        )
    end
    -- An empty file still has one logical empty line in a Neovim buffer.
    if #lines == 0 then
        lines = { "" }
    end
    local line_count = #lines
    local first, last, range_error = validate_range(start_line, end_line, line_count)
    if range_error ~= nil then
        return fail("invalid_params", range_error)
    end
    local result = {}
    for index = first + 1, last do
        result[#result + 1] = lines[index]
    end
    return vim.json.encode({ result = table.concat(result, "\n") })
end
