local params_raw = ...
local params = vim.json.decode(params_raw)

-- Convert to 1-based row for Vim (col is already 0-based)
params.position.line = params.position.line + 1

-- Function to navigate to file by URI
local function navigate_to_file(file_uri)
    -- Convert URI to file path
    local file_path = vim.uri_to_fname(file_uri)

    -- Check if file exists first
    if vim.fn.filereadable(file_path) == 0 then
        return vim.json.encode({ err_msg = "File not found or not readable: " .. file_path })
    end

    -- Check if the file is already open in a buffer
    for _, buf in ipairs(vim.api.nvim_list_bufs()) do
        if vim.api.nvim_buf_is_valid(buf) then
            local bufname = vim.api.nvim_buf_get_name(buf)
            local buf_path = vim.fn.fnamemodify(bufname, ":p")
            local target_path = vim.fn.fnamemodify(file_path, ":p")
            if buf_path == target_path then
                vim.cmd("buffer " .. buf)
                return true
            end
        end
    end

    -- If not open, edit the file
    vim.cmd("edit " .. vim.fn.fnameescape(file_path))
    return true
end

local result = navigate_to_file(params.textDocument.uri)
if type(result) == "string" then
    -- navigate_to_file returned JSON encoded error
    return result
end

-- Set the cursor position
local current_buf = vim.api.nvim_get_current_buf()

-- Verify the caller's expectation in this same target-side call, so the
-- client can never drift to another buffer between the check and the move.
if params.expected ~= nil then
    local function fail(msg, observed)
        local suffix = ""
        if observed ~= nil then
            suffix = " (" .. vim.json.encode(observed) .. ")"
        end
        return vim.json.encode({ err_msg = "context_changed: " .. msg .. suffix })
    end
    if params.expected.buffer_id ~= nil and current_buf ~= params.expected.buffer_id then
        return fail("target buffer changed", { buffer_id = current_buf })
    end
    if params.expected.path ~= nil then
        local actual = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(current_buf), ":p")
        if actual ~= vim.fn.fnamemodify(params.expected.path, ":p") then
            return fail("document path changed", { path = actual })
        end
    end
    if params.expected.changedtick ~= nil then
        local tick = vim.api.nvim_buf_get_changedtick(current_buf)
        if tick ~= params.expected.changedtick then
            return fail("document changed since it was read", { changedtick = tick })
        end
    end
end

-- Set cursor position
vim.api.nvim_win_set_cursor(0, { params.position.line, params.position.character })

-- Return success information with the correct contract
local current_bufname = vim.api.nvim_buf_get_name(current_buf)
local cursor_pos = vim.api.nvim_win_get_cursor(0)
-- Convert back to 0-based for the return value
local line = cursor_pos[1] - 1
local column = cursor_pos[2]
return vim.json.encode({
    result = {
        path = current_bufname,
        line = line,
        column = column,
    },
})
