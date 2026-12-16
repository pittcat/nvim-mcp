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

local function border_offsets(border)
    -- Default border offsets. A resolved border table has 8 entries in the
    -- order: top-left, top, top-right, right, bottom-right, bottom,
    -- bottom-left, left. An empty string hides that side.
    if border == nil or border == vim.NIL or border == false or border == "none" then
        return 0, 0, 0, 0
    end
    if type(border) == "table" then
        local function present(value, fallback)
            if value == nil then return fallback end
            if type(value) == "table" then
                return value[1] ~= nil and value[1] ~= ""
            end
            return value ~= ""
        end
        local top = present(border[2], true) or present(border[1], false) or present(border[3], false)
        local bottom = present(border[6], true) or present(border[5], false) or present(border[7], false)
        local left = present(border[8], true) or present(border[1], false) or present(border[7], false)
        local right = present(border[4], true) or present(border[3], false) or present(border[5], false)
        return top and 1 or 0, bottom and 1 or 0, left and 1 or 0, right and 1 or 0
    end
    return 1, 1, 1, 1
end

local function window_info(win)
    local config = vim.api.nvim_win_get_config(win)
    local buf = vim.api.nvim_win_get_buf(win)
    local valid_buf = vim.api.nvim_buf_is_valid(buf)
    local lines = {}
    if valid_buf then
        lines = vim.api.nvim_buf_get_lines(buf, 0, math.min(200, vim.api.nvim_buf_line_count(buf)), false)
    end
    local width = config.width or vim.api.nvim_win_get_width(win)
    local height = config.height or vim.api.nvim_win_get_height(win)
    local pos = { 0, 0 }
    local ok_pos, got = pcall(vim.api.nvim_win_get_position, win)
    if ok_pos and type(got) == "table" then
        pos = got
    end
    local outer_row, outer_col = pos[1] or 0, pos[2] or 0
    local top_border, bottom_border, left_border, right_border = border_offsets(config.border)
    local content_row = outer_row + top_border
    local content_col = outer_col + left_border
    local floating = type(config.relative) == "string" and config.relative ~= ""
    return {
        win = win,
        buffer = buf,
        floating = floating,
        relative = config.relative,
        anchor = config.anchor,
        row = config.row,
        col = config.col,
        config_row = config.row,
        config_col = config.col,
        border = config.border,
        width = width,
        height = height,
        focusable = config.focusable,
        zindex = config.zindex or 0,
        style = config.style,
        focus = config.focus,
        hide = config.hide or false,
        first_line = lines[1],
        lines = lines,
        text = table.concat(lines, "\n"),
        screen_row = content_row,
        screen_col = content_col,
        end_row = content_row + height - 1,
        end_col = content_col + width - 1,
        screen = {
            row = content_row,
            col = content_col,
            width = width,
            height = height,
            end_row = content_row + height - 1,
            end_col = content_col + width - 1,
            outer_row = outer_row,
            outer_col = outer_col,
            outer_width = width + left_border + right_border,
            outer_height = height + top_border + bottom_border,
        },
        source = "observed",
        basis = "nvim_win_get_config, nvim_win_get_position, nvim_win_get_width/height and buffer lines",
    }
end

local function apply_occlusion(floats)
    -- Sort a copy by zindex descending so higher floats mask lower content.
    local ordered = {}
    for i, entry in ipairs(floats) do
        ordered[i] = entry
    end
    table.sort(ordered, function(a, b)
        if a.zindex == b.zindex then return a.win < b.win end
        return a.zindex > b.zindex
    end)
    for _, target in ipairs(floats) do
        local higher = {}
        for _, other in ipairs(ordered) do
            if other.win ~= target.win and other.zindex > target.zindex then
                local a, b = other.screen, target.screen
                if a.row < b.row + b.height and a.row + a.height > b.row
                    and a.col < b.col + b.width and a.col + a.width > b.col then
                    table.insert(higher, other)
                end
            end
        end
        local occluded_by = {}
        local all_cells = target.width * target.height
        local covered_cells = 0
        local visible_lines = {}
        for _, other in ipairs(higher) do
            table.insert(occluded_by, other.win)
        end
        for line_index, line in ipairs(target.lines) do
            local row = target.screen.row + line_index - 1
            local out = {}
            local col = 0
            local char_index = 0
            local char_count = vim.fn.strchars(line, 1)
            local visible_any = false
            while char_index < char_count do
                local cp = vim.fn.strcharpart(line, char_index, 1, 1)
                if cp == "" then break end
                local char_width = vim.fn.strdisplaywidth(cp)
                if char_width < 1 then char_width = 1 end
                local screen_col = target.screen.col + col
                local covered = row < target.screen.row or row > target.screen.end_row
                    or screen_col < target.screen.col or screen_col + char_width - 1 > target.screen.end_col
                if not covered then
                    for _, other in ipairs(higher) do
                        local a = other.screen
                        if row >= a.row and row <= a.end_row
                            and screen_col <= a.end_col and screen_col + char_width - 1 >= a.col then
                            covered = true
                            break
                        end
                    end
                end
                if covered then
                    for _ = 1, char_width do table.insert(out, " ") end
                    covered_cells = covered_cells + char_width
                else
                    table.insert(out, cp)
                    visible_any = true
                end
                col = col + char_width
                char_index = char_index + 1
            end
            table.insert(visible_lines, table.concat(out))
            if not visible_any then
                -- keep count of fully hidden lines implicit
            end
        end
        -- Geometric coverage of the content rectangle: a higher float that
        -- completely covers this window's rectangle means none of its text
        -- can be considered visible, even when the buffer has short lines.
        local covered_rect = 0
        if all_cells > 0 then
            for row = target.screen.row, target.screen.end_row do
                for col = target.screen.col, target.screen.end_col do
                    local hidden = false
                    for _, other in ipairs(higher) do
                        local a = other.screen
                        if row >= a.row and row <= a.end_row
                            and col >= a.col and col <= a.end_col then
                            hidden = true
                            break
                        end
                    end
                    if hidden then
                        covered_rect = covered_rect + 1
                    end
                end
            end
        end
        target.occluded_by = occluded_by
        target.visible = #higher == 0 or covered_rect < all_cells
        target.fully_occluded = all_cells > 0 and covered_rect >= all_cells
        target.visible_lines = visible_lines
        target.visible_text = table.concat(visible_lines, "\n")
        target.source = "observed"
        target.basis = "nvim_win_get_config/position plus zindex overlap masking of higher floating windows"
    end
end

local function observe_window()
    local win = opt(params.win) or vim.api.nvim_get_current_win()
    if not vim.api.nvim_win_is_valid(win) then
        return { error = { code = "invalid_params", message = "window is not valid: " .. tostring(win) } }
    end
    local data = window_info(win)
    data.lines = {}
    for index, line in ipairs(vim.api.nvim_buf_get_lines(data.buffer, 0, math.min(20, vim.api.nvim_buf_line_count(data.buffer)), false)) do
        data.lines[index] = line
    end
    data.source = "observed"
    data.basis = "nvim_win_get_config and buffer lines of the window"
    return { data = data }
end

local function observe_floats()
    local tabpage = vim.api.nvim_get_current_tabpage()
    local windows = {}
    local floats = {}
    for _, win in ipairs(vim.api.nvim_list_wins()) do
        -- Restrict the observation to the current tabpage explicitly, so a
        -- same-named float on another tabpage can never be returned.
        if vim.api.nvim_win_get_tabpage(win) == tabpage then
            local info = window_info(win)
            table.insert(windows, info)
            if info.floating then
                table.insert(floats, info)
            end
        end
    end
    apply_occlusion(floats)
    return {
        data = {
            tabpage = tabpage,
            windows = windows,
            floats = floats,
            count = #floats,
            visible_count = (function()
                local n = 0
                for _, item in ipairs(floats) do if item.visible then n = n + 1 end end
                return n
            end)(),
            source = "observed",
            basis = "current tabpage windows from nvim_list_wins with float config, screen position, borders and z-order occlusion",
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
elseif op == "floats" then
    return observe_floats()
elseif op == "complete" then
    return observe_complete()
elseif op == "extmarks" then
    return observe_extmarks()
elseif op == "statusline" then
    return observe_statusline()
end
return { error = { code = "invalid_params", message = "unknown op: " .. tostring(op) } }
