-- Observation probes for input-driven behavior (R15).
-- Read-only: these probes only report Neovim state.
local params = vim.json.decode(...)
local op = params.op

local function opt(value)
    if value == nil or value == vim.NIL then
        return nil
    end
    return value
end

local function observe_window()
    local win = opt(params.win) or vim.api.nvim_get_current_win()
    if not vim.api.nvim_win_is_valid(win) then
        return { error = { code = "invalid_params", message = "window is not valid: " .. tostring(win) } }
    end
    local config = vim.api.nvim_win_get_config(win)
    local buf = vim.api.nvim_win_get_buf(win)
    local lines = {}
    if vim.api.nvim_buf_is_valid(buf) then
        lines = vim.api.nvim_buf_get_lines(buf, 0, math.min(20, vim.api.nvim_buf_line_count(buf)), false)
    end
    return {
        data = {
            win = win,
            buffer = buf,
            floating = type(config.relative) == "string" and config.relative ~= "",
            relative = config.relative,
            anchor = config.anchor,
            row = config.row,
            col = config.col,
            border = config.border,
            width = config.width,
            height = config.height,
            focusable = config.focusable,
            zindex = config.zindex,
            style = config.style,
            first_line = lines[1],
            lines = lines,
            source = "observed",
            basis = "nvim_win_get_config and buffer lines of the window",
        },
    }
end

local function observe_complete()
    local info = vim.fn.complete_info()
    local editor_mode = vim.api.nvim_get_mode().mode or ""
    local complete_mode = info.mode
    if type(complete_mode) == "table" then
        local parts = {}
        for _, item in ipairs(complete_mode) do
            table.insert(parts, tostring(item))
        end
        complete_mode = table.concat(parts, ",")
    end
    local limit = opt(params.limit) or 50
    local items = {}
    local all = info.items or {}
    for index, item in ipairs(all) do
        if index > limit then
            break
        end
        table.insert(items, {
            word = item.word,
            abbr = item.abbr,
            menu = item.menu,
            kind = item.kind,
            info = item.info,
        })
    end
    return {
        data = {
            mode = editor_mode,
            mode_contains_ic = editor_mode:find("ic", 1, true) ~= nil,
            complete_mode = complete_mode,
            selected = info.selected,
            item_count = #all,
            items = items,
            pum_visible = vim.fn.pumvisible() == 1,
            source = "observed",
            basis = "complete_info() and nvim_get_mode()",
        },
    }
end

local function observe_extmarks()
    local buf = opt(params.buffer) or vim.api.nvim_get_current_buf()
    if not vim.api.nvim_buf_is_valid(buf) then
        return { error = { code = "invalid_params", message = "buffer is not valid: " .. tostring(buf) } }
    end
    local ns = opt(params.ns_id) or -1
    local limit = opt(params.limit) or 100
    local ok, marks = pcall(vim.api.nvim_buf_get_extmarks, buf, ns, { 0, 0 }, { -1, -1 }, { details = true })
    if not ok then
        return { error = { code = "invalid_params", message = tostring(marks) } }
    end
    local out = {}
    for _, mark in ipairs(marks) do
        if #out >= limit then
            break
        end
        local details = mark[4] or {}
        table.insert(out, {
            id = mark[1],
            row = mark[2],
            col = mark[3],
            ns_id = details.ns_id or ns,
            virt_text = details.virt_text,
            virt_text_pos = details.virt_text_pos,
            priority = details.priority or 0,
            hl_group = details.hl_group,
            virt_lines = details.virt_lines,
            end_row = details.end_row,
            end_col = details.end_col,
            right_gravity = details.right_gravity,
            has_virt_text = details.virt_text ~= nil,
        })
    end
    return {
        data = {
            buffer = buf,
            ns_id = ns,
            count = #marks,
            extmarks = out,
            source = "observed",
            basis = "nvim_buf_get_extmarks with details",
        },
    }
end

local function observe_statusline()
    local expression = opt(params.expression)
    if expression == nil or expression == "" then
        expression = vim.o.statusline
    end
    if expression == nil or expression == "" then
        return {
            error = {
                code = "invalid_params",
                message = "no statusline expression: pass expression or set the 'statusline' option",
            },
        }
    end
    local ok, result = pcall(vim.api.nvim_eval_statusline, expression, {})
    if not ok then
        return { error = { code = "invalid_params", message = tostring(result) } }
    end
    return {
        data = {
            expression = expression,
            str = result.str,
            width = result.width,
            highlight_count = result.highlights and #result.highlights or 0,
            source = "observed",
            basis = "nvim_eval_statusline",
        },
    }
end

if op == "window" then
    return observe_window()
elseif op == "complete" then
    return observe_complete()
elseif op == "extmarks" then
    return observe_extmarks()
elseif op == "statusline" then
    return observe_statusline()
end
return { error = { code = "invalid_params", message = "unknown op: " .. tostring(op) } }
