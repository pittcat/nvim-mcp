local params_raw = ...
local params = vim.json.decode(params_raw)

local expected = params.expected
local position = params.position
local mode = params.mode or "switch"
local force_split = params.force_split == true
local center = params.center == true

local function encode(value)
    return vim.json.encode(value)
end

local function fail(prefix, message, observed)
    local payload = { err_msg = prefix .. ": " .. message }
    if observed ~= nil then
        payload.observed = observed
    end
    return encode(payload)
end

local function context_fail(message, observed)
    local suffix = ""
    if observed ~= nil then
        suffix = " (" .. encode(observed) .. ")"
    end
    return encode({ err_msg = "context_changed: " .. message .. suffix })
end

if mode ~= "switch" and mode ~= "show" then
    return fail("invalid_params", "unknown navigation mode: " .. tostring(mode))
end

local function uv()
    return vim.uv or vim.loop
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
    local ok, resolved = pcall(uv().fs_realpath, abs)
    if ok and resolved ~= nil then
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

local function find_buffer_for_path(path)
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

local file_path = vim.uri_to_fname(params.textDocument.uri)
if file_path == nil or file_path == "" then
    return fail("invalid_params", "target document has no file path")
end

local target_abs = abspath(file_path)
local readable = vim.fn.filereadable(file_path) == 1

local buf = find_buffer_for_path(file_path)
local created_buffer = false
if buf == nil then
    if not readable then
        return fail("invalid_target", "File not found or not readable: " .. target_abs)
    end
    buf = vim.fn.bufadd(file_path)
    created_buffer = true
end
if not vim.api.nvim_buf_is_valid(buf) then
    return fail("invalid_target", "target buffer is no longer valid")
end
if not vim.api.nvim_buf_is_loaded(buf) then
    if not readable then
        return fail("invalid_target", "File not found or not readable: " .. target_abs)
    end
    local ok, load_err = pcall(vim.fn.bufload, buf)
    if not ok then
        if created_buffer and vim.api.nvim_buf_is_valid(buf) then
            pcall(vim.api.nvim_buf_delete, buf, { force = false })
        end
        return fail("invalid_target", "could not load target buffer: " .. tostring(load_err))
    end
end

local function cleanup_created_buffer()
    if created_buffer and buf ~= nil and vim.api.nvim_buf_is_valid(buf) then
        local shown = false
        for _, win in ipairs(vim.api.nvim_list_wins()) do
            if vim.api.nvim_win_is_valid(win) and vim.api.nvim_win_get_buf(win) == buf then
                shown = true
                break
            end
        end
        if not shown and not vim.bo[buf].modified then
            pcall(vim.api.nvim_buf_delete, buf, { force = false })
        end
    end
end

local function verify_expected()
    if expected == nil then
        return nil
    end
    if expected.buffer_id ~= nil and buf ~= expected.buffer_id then
        return context_fail("target buffer changed", { buffer_id = buf })
    end
    if expected.path ~= nil then
        local actual = vim.api.nvim_buf_get_name(buf)
        if actual == "" then
            actual = target_abs
        end
        if not same_path(actual, expected.path) then
            return context_fail("document path changed", { path = actual })
        end
    end
    if expected.changedtick ~= nil then
        local tick = vim.api.nvim_buf_get_changedtick(buf)
        if tick ~= expected.changedtick then
            return context_fail("document changed since it was read", { changedtick = tick })
        end
    end
    return nil
end

local function verify_position()
    if not vim.api.nvim_buf_is_valid(buf) then
        return fail("invalid_target", "target buffer is no longer valid")
    end
    local line = position.line
    local col = position.character
    if type(line) ~= "number" or type(col) ~= "number" or line % 1 ~= 0 or col % 1 ~= 0 then
        return fail("invalid_params", "position line and character must be integers")
    end
    local line_count = vim.api.nvim_buf_line_count(buf)
    if line < 0 or line >= line_count then
        return fail(
            "invalid_params",
            ("line %d is outside the document (0..%d)"):format(line, line_count - 1)
        )
    end
    local text = vim.api.nvim_buf_get_lines(buf, line, line + 1, false)[1] or ""
    if col < 0 or col > #text then
        return fail(
            "invalid_params",
            ("column %d is outside line %d (0..%d bytes)"):format(col, line, #text)
        )
    end
    if col < #text then
        local byte = text:byte(col + 1)
        if byte >= 0x80 and byte <= 0xBF then
            return fail(
                "invalid_params",
                ("column %d splits a multibyte character on line %d"):format(col, line)
            )
        end
    end
    return nil
end

-- Revalidate after loading: BufRead autocmds may edit the buffer or move
-- between buffers before anything becomes visible.
local expected_error = verify_expected()
if expected_error ~= nil then
    cleanup_created_buffer()
    return expected_error
end
local position_error = verify_position()
if position_error ~= nil then
    cleanup_created_buffer()
    return position_error
end

local orig_focus_win = vim.api.nvim_get_current_win()
local orig_tab = vim.api.nvim_get_current_tabpage()

local function is_float(win)
    local ok, config = pcall(vim.api.nvim_win_get_config, win)
    return ok and config.relative ~= nil and config.relative ~= ""
end

local function is_normal_file_window(win)
    if not vim.api.nvim_win_is_valid(win) then
        return false
    end
    if is_float(win) then
        return false
    end
    local b = vim.api.nvim_win_get_buf(win)
    if not vim.api.nvim_buf_is_valid(b) then
        return false
    end
    if vim.bo[b].buftype ~= "" then
        return false
    end
    return true
end

local function can_replace_window(win)
    if not is_normal_file_window(win) then
        return false
    end
    local b = vim.api.nvim_win_get_buf(win)
    if b == buf then
        return true
    end
    if vim.bo[b].modified then
        return false
    end
    return true
end

local function choose_window()
    local wins = vim.api.nvim_tabpage_list_wins(orig_tab)
    -- 1. Reuse a window already showing the target buffer.
    for _, win in ipairs(wins) do
        if is_normal_file_window(win) and vim.api.nvim_win_get_buf(win) == buf then
            return win, true, false
        end
    end
    if not force_split then
        -- 2. Reuse an ordinary file window that can be replaced safely.
        for _, win in ipairs(wins) do
            if can_replace_window(win) then
                return win, true, false
            end
        end
    end
    -- 3. Open a split without changing the current window.
    local ok, newwin = pcall(vim.api.nvim_open_win, buf, false, {
        split = "right",
        win = orig_focus_win,
    })
    if ok and newwin ~= nil and vim.api.nvim_win_is_valid(newwin) then
        return newwin, false, true
    end
    -- Fallback for older Neovim versions without nvim_open_win split.
    local current = vim.api.nvim_get_current_win()
    local split_ok, split_result = pcall(vim.cmd, "botright vsplit")
    local created = vim.api.nvim_get_current_win()
    if not split_ok then
        return nil, false, false, tostring(split_result)
    end
    vim.api.nvim_win_set_buf(created, buf)
    if vim.api.nvim_win_is_valid(current) then
        vim.api.nvim_set_current_win(current)
    end
    return created, false, true
end

local function close_created_window(win)
    if win == nil or not vim.api.nvim_win_is_valid(win) then
        return
    end
    if vim.api.nvim_win_get_buf(win) ~= buf then
        return
    end
    pcall(vim.api.nvim_win_close, win, true)
end

if mode == "switch" then
    local win = vim.api.nvim_get_current_win()
    local ok, switch_err = pcall(vim.api.nvim_win_set_buf, win, buf)
    if not ok then
        cleanup_created_buffer()
        return fail("invalid_target", "could not show target buffer: " .. tostring(switch_err))
    end
    expected_error = verify_expected()
    if expected_error ~= nil then
        cleanup_created_buffer()
        return expected_error
    end
    position_error = verify_position()
    if position_error ~= nil then
        cleanup_created_buffer()
        return position_error
    end
    local set_ok, set_err = pcall(vim.api.nvim_win_set_cursor, win, { position.line + 1, position.character })
    if not set_ok then
        cleanup_created_buffer()
        return fail("invalid_params", "could not set cursor: " .. tostring(set_err))
    end
    if center then
        pcall(vim.api.nvim_win_call, win, function()
            vim.cmd("normal! zz")
        end)
    end
    local cursor = vim.api.nvim_win_get_cursor(win)
    local actual_buf = vim.api.nvim_win_get_buf(win)
    return encode({
        result = {
            path = vim.api.nvim_buf_get_name(actual_buf),
            line = cursor[1] - 1,
            column = cursor[2],
            buffer_id = actual_buf,
            window_id = win,
            focus_preserved = vim.api.nvim_get_current_win() == orig_focus_win,
            reused_window = false,
            created_window = false,
            centered = center,
        },
    })
end

-- Show mode: present in an existing/reused window or a new split, without
-- changing which window has keyboard focus.
local target_win, reused, created, choose_err = choose_window()
if target_win == nil then
    cleanup_created_buffer()
    return fail("invalid_target", "could not find or create a window: " .. tostring(choose_err))
end

expected_error = verify_expected()
if expected_error ~= nil then
    close_created_window(target_win)
    cleanup_created_buffer()
    return expected_error
end
position_error = verify_position()
if position_error ~= nil then
    close_created_window(target_win)
    cleanup_created_buffer()
    return position_error
end

local ok, show_err = pcall(function()
    if vim.api.nvim_win_get_buf(target_win) ~= buf then
        vim.api.nvim_win_set_buf(target_win, buf)
    end
    vim.api.nvim_win_set_cursor(target_win, { position.line + 1, position.character })
    if center then
        vim.api.nvim_win_call(target_win, function()
            vim.cmd("normal! zz")
        end)
    end
end)
if not ok then
    close_created_window(target_win)
    cleanup_created_buffer()
    return fail("invalid_params", "could not show target position: " .. tostring(show_err))
end

-- After display, re-read actual state. A callback may still have changed the
-- window; only clean up the window we created if it is still under control.
local actual_buf = vim.api.nvim_win_get_buf(target_win)
local actual_win = vim.api.nvim_get_current_win()
if actual_buf ~= buf then
    close_created_window(target_win)
    cleanup_created_buffer()
    return context_fail("target window changed after navigation", {
        buffer_id = actual_buf,
        window_id = target_win,
        current_window = actual_win,
    })
end
local cursor = vim.api.nvim_win_get_cursor(target_win)
local focus_preserved = actual_win == orig_focus_win
if not focus_preserved then
    -- Our own split creation restores focus; an external callback moved it.
    -- Report the actual state instead of rolling back the user's action.
    return context_fail("input focus changed during navigation", {
        buffer_id = actual_buf,
        window_id = target_win,
        current_window = actual_win,
        line = cursor[1] - 1,
        column = cursor[2],
    })
end

return encode({
    result = {
        path = vim.api.nvim_buf_get_name(actual_buf),
        line = cursor[1] - 1,
        column = cursor[2],
        buffer_id = actual_buf,
        window_id = target_win,
        focus_preserved = focus_preserved,
        reused_window = reused,
        created_window = created,
        centered = center,
    },
})
