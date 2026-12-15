local params_raw = ...
local params = vim.json.decode(params_raw)

local start_line = params.start_line
local end_line = params.end_line

-- Verify the caller's expectation in this same target-side call, so the read
-- can never observe a different buffer or an edited buffer than expected.
if params.expected ~= nil then
    local function fail(msg, observed)
        local suffix = ""
        if observed ~= nil then
            suffix = " (" .. vim.json.encode(observed) .. ")"
        end
        return vim.json.encode({ err_msg = "context_changed: " .. msg .. suffix })
    end
    local buf
    if params.expected.buffer_id ~= nil then
        if params.buffer_id ~= nil and params.buffer_id ~= params.expected.buffer_id then
            return fail("target buffer changed", { buffer_id = params.buffer_id })
        end
        if not vim.api.nvim_buf_is_valid(params.expected.buffer_id) then
            return fail("document buffer is no longer valid", { buffer_id = params.expected.buffer_id })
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
            return fail("document is no longer loaded", { path = wanted })
        end
    end
    if buf ~= nil then
        if not vim.api.nvim_buf_is_valid(buf) then
            return fail("document buffer is no longer valid", { buffer_id = buf })
        end
        local actual = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(buf), ":p")
        for _, want in ipairs({ params.expected.path, params.file_path }) do
            if want ~= nil and actual ~= vim.fn.fnamemodify(want, ":p") then
                return fail("document path changed", { path = actual })
            end
        end
        if params.expected.changedtick ~= nil then
            local tick = vim.api.nvim_buf_get_changedtick(buf)
            if tick ~= params.expected.changedtick then
                return fail("document changed since it was read", { changedtick = tick })
            end
        end
        -- The verified buffer is now the read source.
        params.buffer_id = buf
        params.file_path = nil
    end
end

if params.buffer_id ~= nil then
    local lines = vim.api.nvim_buf_get_lines(params.buffer_id, start_line, end_line, false)
    return vim.json.encode({ result = table.concat(lines, "\n") })
else
    local lines = vim.fn.readfile(params.file_path)
    local result = {}

    if end_line < 0 then
        end_line = #lines + 1 + end_line
    end

    for i = start_line, math.min(end_line, #lines) do
        result[#result + 1] = lines[i]
    end

    return vim.json.encode({ result = table.concat(result, "\n") })
end
