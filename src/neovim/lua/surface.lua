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
    local resolved_ok, resolved = pcall(uv.fs_realpath, abs)
    if resolved_ok and resolved ~= nil then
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

local function read_disk_lines(path)
    local stat_ok, stat = pcall(uv.fs_stat, path)
    if not stat_ok or stat == nil then
        return nil, "missing_file"
    end
    if stat.type ~= "file" then
        return nil, "not_regular_file"
    end
    local read_ok, lines = pcall(vim.fn.readfile, path)
    if not read_ok then
        return nil, "read_failed"
    end
    if #lines == 0 then
        lines = { "" }
    end
    return lines, nil
end

local function lines_equal(a, b)
    if #a ~= #b then
        return false
    end
    for index = 1, #a do
        if a[index] ~= b[index] then
            return false
        end
    end
    return true
end

local function window_cursors(buf)
    local saved = {}
    for _, win in ipairs(vim.api.nvim_list_wins()) do
        if vim.api.nvim_win_is_valid(win) and vim.api.nvim_win_get_buf(win) == buf then
            local cursor = vim.api.nvim_win_get_cursor(win)
            saved[#saved + 1] = { win = win, row = cursor[1], col = cursor[2] }
        end
    end
    return saved
end

local function restore_cursors(buf, saved)
    local line_count = vim.api.nvim_buf_line_count(buf)
    for _, entry in ipairs(saved) do
        if vim.api.nvim_win_is_valid(entry.win) and vim.api.nvim_win_get_buf(entry.win) == buf then
            local row = math.max(1, math.min(entry.row, line_count))
            local line = vim.api.nvim_buf_get_lines(buf, row - 1, row, false)[1] or ""
            local col = math.max(0, math.min(entry.col, #line))
            local byte = line:byte(col + 1)
            if col < #line and byte ~= nil and byte >= 0x80 and byte <= 0xBF then
                while col > 0 do
                    local previous = line:byte(col)
                    if previous == nil or previous < 0x80 or previous > 0xBF then
                        break
                    end
                    col = col - 1
                end
            end
            pcall(vim.api.nvim_win_set_cursor, entry.win, { row, col })
        end
    end
end

local function sync_file(path, options)
    options = options or {}
    local abs = abspath(path)
    if abs == nil then
        return { path = path, status = "skipped", reason = "missing_path" }
    end
    local buf = find_buffer(abs)
    if buf == nil then
        return {
            path = abs,
            status = "not_loaded",
            reason = "file is not open in Neovim; skipped",
        }
    end
    if not vim.api.nvim_buf_is_valid(buf) or not vim.api.nvim_buf_is_loaded(buf) then
        return {
            path = abs,
            status = "not_loaded",
            reason = "buffer is not loaded",
            buffer_id = buf,
        }
    end
    if vim.bo[buf].buftype ~= "" or not vim.bo[buf].modifiable then
        return {
            path = abs,
            status = "skipped",
            reason = "buffer is not a normal modifiable file buffer",
            buffer_id = buf,
            modified = vim.bo[buf].modified,
        }
    end
    local disk_lines, disk_error = read_disk_lines(abs)
    if disk_lines == nil then
        local status = "missing_file"
        if disk_error == "not_regular_file" then
            status = "skipped"
        end
        return {
            path = abs,
            status = status,
            reason = disk_error,
            buffer_id = buf,
            modified = vim.bo[buf].modified,
            changedtick = vim.api.nvim_buf_get_changedtick(buf),
        }
    end
    local buffer_lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    local disk_differs = not lines_equal(buffer_lines, disk_lines)
    local tick_before = vim.api.nvim_buf_get_changedtick(buf)
    if vim.bo[buf].modified then
        return {
            path = abs,
            status = "conflict",
            reason = "buffer has unsaved changes; text and modified flag were preserved",
            buffer_id = buf,
            modified = true,
            changedtick = tick_before,
            disk_differs = disk_differs,
            attribution = "unknown",
        }
    end
    if not disk_differs then
        return {
            path = abs,
            status = "unchanged",
            buffer_id = buf,
            modified = false,
            changedtick = tick_before,
            changed = false,
        }
    end
    local saved_cursors = window_cursors(buf)
    local reload_ok, reload_err = pcall(function()
        vim.api.nvim_buf_call(buf, function()
            vim.cmd("silent keepalt edit!")
        end)
    end)
    if not reload_ok then
        return {
            path = abs,
            status = "error",
            reason = "reload_failed: " .. tostring(reload_err),
            buffer_id = buf,
            modified = vim.bo[buf].modified,
            changedtick = tick_before,
        }
    end
    if not vim.api.nvim_buf_is_valid(buf) or not vim.api.nvim_buf_is_loaded(buf) then
        return {
            path = abs,
            status = "error",
            reason = "buffer_invalid_after_reload",
        }
    end
    restore_cursors(buf, saved_cursors)
    local tick_after = vim.api.nvim_buf_get_changedtick(buf)
    local modified_after = vim.bo[buf].modified
    local refreshed_lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
    local content_matches = lines_equal(refreshed_lines, disk_lines)
    local spec = nil
    if modified_after == false and options.marks == true then
        local lib = rawget(_G, "__nvim_mcp_review_lib")
        if lib ~= nil then
            local attribution = lib.verify_attribution(options.verification, buffer_lines, disk_lines)
            spec = {
                buf = buf,
                old_lines = buffer_lines,
                new_lines = disk_lines,
                attribution = attribution,
            }
        end
    end
    return {
        path = abs,
        status = modified_after and "error" or "refreshed",
        reason = modified_after and "buffer became modified during reload" or nil,
        buffer_id = buf,
        modified = modified_after,
        changed = true,
        changedtick = tick_after,
        previous_changedtick = tick_before,
        content_matches_disk = content_matches,
        attribution = "external",
    }, spec
end

if params.op == "sync" then
    local files = params.files
    if type(files) ~= "table" then
        return fail("invalid_params", "files must be an array")
    end
    if #files > 200 then
        return fail("invalid_params", "too many files in one sync request")
    end
    local results = {}
    local specs = {}
    local spec_indices = {}
    local marks_enabled = params.marks == true
    for _, item in ipairs(files) do
        local path = item
        local verification = nil
        if type(item) == "table" then
            path = item.path
            verification = item.verification
        end
        if type(path) ~= "string" then
            results[#results + 1] = { status = "skipped", reason = "invalid_path" }
        else
            local result, spec = sync_file(path, {
                marks = marks_enabled,
                verification = verification,
            })
            results[#results + 1] = result
            if spec ~= nil then
                specs[#specs + 1] = spec
                spec_indices[#spec_indices + 1] = #results
            end
        end
    end
    if marks_enabled and #specs > 0 then
        local lib = rawget(_G, "__nvim_mcp_review_lib")
        if lib ~= nil then
            local mark_results = lib.create_diff_marks_batch(specs, "hook")
            for index, result_index in ipairs(spec_indices) do
                local spec = specs[index]
                local mark_result = mark_results[index]
                results[result_index].attribution = spec.attribution or "external"
                if mark_result ~= nil then
                    results[result_index].mark_batch_id = mark_result.batch_id
                    results[result_index].marks_created = mark_result.marks_created or 0
                    results[result_index].mark_counts = mark_result.counts
                    results[result_index].mark_attribution = mark_result.attribution
                    results[result_index].marks_skipped_reason = mark_result.skipped_reason
                end
            end
        else
            for _, result_index in ipairs(spec_indices) do
                results[result_index].marks_skipped_reason = "review_unavailable"
            end
        end
    end
    return ok({ results = results })
end

return fail("invalid_params", "unknown op: " .. tostring(params.op))
