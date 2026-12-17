-- PickerDemo: a small selectable/filterable floating picker used as the
-- example plugin for the plugin-development skill. Public behavior is
-- described in README.md next to this plugin.
local M = {}

local default_items = { 'alpha', 'beta', '中文', '🙂' }

M.config = {
    items = vim.deepcopy(default_items),
    fetch = nil,
    on_select = nil,
    on_close = nil,
    width = 40,
    max_height = 8,
}

local ns = vim.api.nvim_create_namespace('PickerDemoSelection')

local state = {
    open = false,
    win = nil,
    buf = nil,
    origin_win = nil,
    mode = 'list',
    query = '',
    full = {},
    filtered = {},
    selected = 1,
    view_start = 1,
    token = 0,
    fetch = nil,
    on_select = nil,
    on_close = nil,
    group = nil,
    closing = false,
}

local function clamp(value, low, high)
    if high < low then
        high = low
    end
    if value < low then
        return low
    end
    if value > high then
        return high
    end
    return value
end

local function ensure_highlights()
    local normal = vim.api.nvim_get_hl(0, { name = 'Normal', link = false })
    vim.api.nvim_set_hl(0, 'PickerDemoNormal', {
        fg = normal.fg or 0xffffff,
        bg = normal.bg or 0x000000,
        default = false,
    })
    vim.api.nvim_set_hl(0, 'PickerDemoSelection', {
        fg = normal.bg or 0x000000,
        bg = normal.fg or 0xffffff,
        bold = true,
        default = false,
    })
end

local function desired_dimensions(line_count)
    local columns = vim.o.columns
    local rows = vim.o.lines
    local max_width = math.max(1, columns - 2)
    local max_height = math.max(1, rows - 2)
    local width = clamp(M.config.width or 40, 1, max_width)
    local height = clamp(line_count, 1, math.min(M.config.max_height or 8, max_height))
    local outer_width = width + 2
    local outer_height = height + 2
    local row = math.max(0, math.floor((rows - outer_height) / 2))
    local col = math.max(0, math.floor((columns - outer_width) / 2))
    if col + outer_width > columns then
        col = math.max(0, columns - outer_width)
    end
    if row + outer_height > rows then
        row = math.max(0, rows - outer_height)
    end
    return width, height, row, col
end

local function apply_layout(line_count)
    if not state.open or not state.win or not vim.api.nvim_win_is_valid(state.win) then
        return
    end
    local width, height, row, col = desired_dimensions(line_count)
    vim.api.nvim_win_set_config(state.win, {
        relative = 'editor',
        anchor = 'NW',
        row = row,
        col = col,
        width = width,
        height = height,
        border = 'single',
        style = 'minimal',
        zindex = 50,
        focusable = true,
    })
end

local function selected_snapshot()
    local item = state.filtered[state.selected]
    return item
end

local function visible_slice(total)
    local max_height = math.min(M.config.max_height or 8, math.max(1, vim.o.lines - 2))
    local list_rows = max_height
    if state.mode == 'filter' then
        list_rows = math.max(1, list_rows)
    end
    local selected = state.selected
    if total == 0 then
        state.view_start = 1
        return {}
    end
    selected = clamp(selected, 1, total)
    if state.view_start > selected then
        state.view_start = selected
    end
    if selected > state.view_start + list_rows - 1 then
        state.view_start = selected - list_rows + 1
    end
    local max_start = math.max(1, total - list_rows + 1)
    state.view_start = clamp(state.view_start, 1, max_start)
    local last = math.min(total, state.view_start + list_rows - 1)
    local out = {}
    for index = state.view_start, last do
        table.insert(out, state.filtered[index])
    end
    return out
end

local function render()
    if not state.open or not state.buf or not vim.api.nvim_buf_is_valid(state.buf) then
        return
    end
    local total = #state.filtered
    local slice = visible_slice(total)
    local lines = {}
    local selected_line
    if state.mode == 'filter' then
        table.insert(lines, state.query)
        if total == 0 then
            table.insert(lines, 'No matches')
        else
            for _, item in ipairs(slice) do
                table.insert(lines, item)
            end
            if state.selected >= state.view_start and state.selected <= state.view_start + #slice - 1 then
                selected_line = state.selected - state.view_start + 2
            end
        end
    else
        if total == 0 then
            table.insert(lines, 'No matches')
        else
            for _, item in ipairs(slice) do
                table.insert(lines, item)
            end
            if state.selected >= state.view_start and state.selected <= state.view_start + #slice - 1 then
                selected_line = state.selected - state.view_start + 1
            end
        end
    end
    local modifiable = vim.bo[state.buf].modifiable
    vim.bo[state.buf].modifiable = true
    vim.api.nvim_buf_set_lines(state.buf, 0, -1, false, lines)
    vim.api.nvim_buf_clear_namespace(state.buf, ns, 0, -1)
    if selected_line and selected_line >= 1 and selected_line <= #lines then
        local line = lines[selected_line] or ''
        vim.api.nvim_buf_set_extmark(state.buf, ns, selected_line - 1, 0, {
            end_row = selected_line - 1,
            end_col = math.max(1, #line),
            hl_group = 'PickerDemoSelection',
            hl_eol = true,
            priority = 200,
        })
        if state.mode == 'filter' then
            local query_line = lines[1] or ''
            pcall(vim.api.nvim_win_set_cursor, state.win, { 1, #query_line })
        else
            pcall(vim.api.nvim_win_set_cursor, state.win, { selected_line, 0 })
        end
    elseif state.mode == 'list' then
        pcall(vim.api.nvim_win_set_cursor, state.win, { 1, 0 })
    else
        local query_line = lines[1] or ''
        pcall(vim.api.nvim_win_set_cursor, state.win, { 1, #query_line })
    end
    vim.bo[state.buf].modifiable = (state.mode == 'filter') and modifiable or false
    if state.mode ~= 'filter' then
        vim.bo[state.buf].modifiable = false
    end
    apply_layout(#lines)
end

local function refresh_filter_active()
    if #state.filtered == 0 then
        state.selected = 0
        state.view_start = 1
    else
        state.selected = 1
        state.view_start = 1
    end
end

local function local_filter(query, items)
    if query == nil or query == '' then
        return vim.deepcopy(items)
    end
    local needle = query:lower()
    local out = {}
    for _, item in ipairs(items) do
        if tostring(item):lower():find(needle, 1, true) then
            table.insert(out, item)
        end
    end
    return out
end

local function apply_query(query)
    state.query = query or ''
    state.token = state.token + 1
    local token = state.token
    if type(state.fetch) == 'function' then
        local callback = function(results)
            if not state.open or state.buf == nil or token ~= state.token then
                return
            end
            if not vim.api.nvim_buf_is_valid(state.buf) then
                return
            end
            local function commit()
                if not state.open or token ~= state.token or not vim.api.nvim_buf_is_valid(state.buf) then
                    return
                end
                state.filtered = vim.deepcopy(results or {})
                refresh_filter_active()
                render()
            end
            local ok = pcall(vim.schedule, commit)
            if not ok then
                commit()
            end
        end
        local ok, err = pcall(state.fetch, state.query, callback)
        if not ok then
            vim.notify('PickerDemo fetch error: ' .. tostring(err), vim.log.levels.ERROR)
        end
    else
        state.filtered = local_filter(state.query, state.full)
        refresh_filter_active()
        render()
    end
end

local function sync_filter_line()
    if type(state.buf) ~= 'number' or not vim.api.nvim_buf_is_valid(state.buf) then
        return
    end
    local lines = vim.api.nvim_buf_get_lines(state.buf, 0, 1, false)
    local query = lines[1] or ''
    if query ~= state.query then
        apply_query(query)
    end
end

local function move(delta)
    if #state.filtered == 0 then
        return
    end
    local next_index = clamp((state.selected or 1) + delta, 1, #state.filtered)
    if next_index == state.selected then
        return
    end
    state.selected = next_index
    if state.mode == 'filter' then
        vim.cmd('stopinsert')
        state.mode = 'list'
        vim.bo[state.buf].modifiable = false
    end
    render()
end

local function close()
    if not state.open and state.win == nil then
        return
    end
    if state.closing then
        return
    end
    state.closing = true
    state.open = false
    state.token = state.token + 1
    local win = state.win
    local buf = state.buf
    local origin = state.origin_win
    local on_close = state.on_close
    state.win = nil
    state.buf = nil
    state.origin_win = nil
    state.mode = 'list'
    state.query = ''
    state.full = {}
    state.filtered = {}
    state.selected = 1
    state.view_start = 1
    state.fetch = nil
    state.on_select = nil
    state.on_close = nil
    if state.group then
        pcall(vim.api.nvim_del_augroup_by_name, state.group)
        state.group = nil
    end
    if type(win) == 'number' and vim.api.nvim_win_is_valid(win) then
        pcall(vim.cmd, 'stopinsert')
        pcall(vim.api.nvim_win_close, win, true)
    end
    if type(buf) == 'number' and vim.api.nvim_buf_is_valid(buf) then
        pcall(vim.api.nvim_buf_delete, buf, { force = true })
    end
    if type(origin) == 'number' and vim.api.nvim_win_is_valid(origin) and origin ~= vim.api.nvim_get_current_win() then
        pcall(vim.api.nvim_set_current_win, origin)
    end
    if type(on_close) == 'function' then
        pcall(on_close)
    end
    state.closing = false
end

local function select_current()
    if not state.open then
        return
    end
    if state.mode == 'filter' then
        vim.cmd('stopinsert')
        sync_filter_line()
        state.mode = 'list'
        vim.bo[state.buf].modifiable = false
    end
    if #state.filtered == 0 or state.selected < 1 or state.selected > #state.filtered then
        render()
        return
    end
    local item = selected_snapshot()
    if item == nil then
        return
    end
    local on_select = state.on_select
    state.open = false
    close()
    if type(on_select) == 'function' then
        pcall(on_select, item)
    end
end

local function exit_filter_mode()
    if not state.open or state.mode ~= 'filter' then
        return
    end
    vim.cmd('stopinsert')
    sync_filter_line()
    state.mode = 'list'
    if state.buf and vim.api.nvim_buf_is_valid(state.buf) then
        vim.bo[state.buf].modifiable = false
    end
    render()
end

local function enter_filter_mode()
    if not state.open or state.mode == 'filter' then
        return
    end
    state.mode = 'filter'
    state.query = ''
    state.view_start = 1
    if #state.filtered == 0 then
        state.filtered = vim.deepcopy(state.full)
        state.selected = #state.filtered > 0 and 1 or 0
    end
    if state.buf and vim.api.nvim_buf_is_valid(state.buf) then
        vim.bo[state.buf].modifiable = true
    end
    render()
    if state.buf then
        local lines = vim.api.nvim_buf_get_lines(state.buf, 0, 1, false)
        local text = lines[1] or ''
        pcall(vim.api.nvim_win_set_cursor, state.win, { 1, #text })
        vim.cmd('startinsert!')
    end
end

local function setup_mappings()
    local buf = state.buf
    local map = vim.keymap.set
    map('n', 'q', function()
        close()
    end, { buffer = buf, silent = true, nowait = true })
    map('n', '<Esc>', function()
        close()
    end, { buffer = buf, silent = true, nowait = true })
    map('n', 'j', function()
        move(1)
    end, { buffer = buf, silent = true, nowait = true })
    map('n', 'k', function()
        move(-1)
    end, { buffer = buf, silent = true, nowait = true })
    map('n', '/', function()
        enter_filter_mode()
    end, { buffer = buf, silent = true, nowait = true })
    map('n', '<CR>', function()
        select_current()
    end, { buffer = buf, silent = true, nowait = true })
    map('i', '<Esc>', function()
        exit_filter_mode()
    end, { buffer = buf, silent = true, nowait = true })
    map('i', '<CR>', function()
        select_current()
    end, { buffer = buf, silent = true, nowait = true })
end

local function setup_autocmds()
    local group = vim.api.nvim_create_augroup('PickerDemo', { clear = true })
    state.group = 'PickerDemo'
    vim.api.nvim_create_autocmd('VimResized', {
        group = group,
        callback = function()
            if state.open then
                render()
            end
        end,
    })
    vim.api.nvim_create_autocmd('TextChangedI', {
        group = group,
        buffer = state.buf,
        callback = function()
            if not state.open or state.mode ~= 'filter' then
                return
            end
            vim.schedule(function()
                if state.open and state.mode == 'filter' then
                    local lines = vim.api.nvim_buf_get_lines(state.buf, 0, 1, false)
                    local query = lines[1] or ''
                    if query ~= state.query then
                        apply_query(query)
                    end
                end
            end)
        end,
    })
end

function M.setup(opts)
    opts = opts or {}
    for key, value in pairs(opts) do
        M.config[key] = value
    end
end

function M.state()
    return {
        open = state.open,
        mode = state.mode,
        query = state.query,
        selected = state.selected,
        filtered = vim.deepcopy(state.filtered),
    }
end

function M.set_query(query)
    if not state.open then
        return
    end
    apply_query(query or '')
    if state.buf and vim.api.nvim_buf_is_valid(state.buf) then
        local lines = vim.api.nvim_buf_get_lines(state.buf, 0, 1, false)
        if state.mode == 'filter' or #lines >= 1 then
            -- keep the query line synchronized when filtering visually
            if state.mode == 'filter' then
                local current = vim.api.nvim_buf_get_lines(state.buf, 0, 1, false)[1] or ''
                if current ~= (query or '') then
                    vim.bo[state.buf].modifiable = true
                    vim.api.nvim_buf_set_lines(state.buf, 0, 1, false, { query or '' })
                    vim.bo[state.buf].modifiable = (state.mode == 'filter')
                end
            end
        end
    end
end

function M.open(opts)
    opts = opts or {}
    if state.open and type(state.win) == 'number' and vim.api.nvim_win_is_valid(state.win) then
        pcall(vim.api.nvim_set_current_win, state.win)
        return state.win
    end
    if state.open then
        close()
    end
    ensure_highlights()
    local items = opts.items or M.config.items or default_items
    local fetch = opts.fetch or M.config.fetch
    local on_select = opts.on_select or M.config.on_select
    local on_close = opts.on_close or M.config.on_close
    state.origin_win = vim.api.nvim_get_current_win()
    state.open = true
    state.mode = 'list'
    state.query = ''
    state.full = vim.deepcopy(items)
    state.filtered = vim.deepcopy(items)
    state.selected = #state.filtered > 0 and 1 or 0
    state.view_start = 1
    state.token = state.token + 1
    state.fetch = fetch
    state.on_select = on_select
    state.on_close = on_close

    local buf = vim.api.nvim_create_buf(false, true)
    state.buf = buf
    vim.bo[buf].swapfile = false
    vim.bo[buf].bufhidden = 'wipe'
    vim.bo[buf].buftype = 'nofile'
    vim.bo[buf].modifiable = false
    vim.bo[buf].filetype = 'picker'
    local width, height, row, col = desired_dimensions(math.max(1, #state.filtered))
    local win = vim.api.nvim_open_win(buf, true, {
        relative = 'editor',
        anchor = 'NW',
        row = row,
        col = col,
        width = width,
        height = height,
        border = 'single',
        style = 'minimal',
        zindex = 50,
        focusable = true,
    })
    state.win = win
    vim.wo[win].wrap = false
    vim.wo[win].winhl = 'Normal:PickerDemoNormal'
    setup_mappings()
    setup_autocmds()
    render()
    return win
end

function M.close()
    close()
end

function M.next()
    move(1)
end

function M.previous()
    move(-1)
end

function M.filter()
    enter_filter_mode()
end

function M.select()
    select_current()
end

return M
