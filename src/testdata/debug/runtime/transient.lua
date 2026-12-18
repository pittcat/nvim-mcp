-- Transient floating-window fixture for live capture tests.
-- Each cycle opens a float and closes it from a later scheduled callback.
local M = {}

function M.run_cycles(cycles, delay_ms)
    cycles = math.max(1, tonumber(cycles) or 2)
    delay_ms = math.max(0, tonumber(delay_ms) or 5)
    local state = { done = false, winids = {}, cycles = cycles }
    local function publish()
        state.completed_at_ms = state.done and math.floor(vim.uv.hrtime() / 1e6) or nil
        vim.g.nvim_mcp_transient_state = vim.json.encode(state)
    end
    publish()
    local function step(index)
        if index > cycles then
            state.done = true
            publish()
            return
        end
        local buf = vim.api.nvim_create_buf(false, true)
        local ok, win = pcall(vim.api.nvim_open_win, buf, true, {
            relative = "editor",
            row = 1,
            col = 1,
            width = 16,
            height = 2,
            border = "single",
        })
        if not ok then
            state.error = tostring(win)
            state.done = true
            publish()
            return
        end
        state.winids[#state.winids + 1] = win
        publish()
        vim.defer_fn(function()
            pcall(vim.api.nvim_win_close, win, true)
            pcall(vim.api.nvim_buf_delete, buf, { force = true })
            vim.defer_fn(function()
                step(index + 1)
            end, delay_ms)
        end, delay_ms)
    end
    step(1)
    return { started = true, cycles = cycles }
end

function M.state()
    local result = { done = false, winids = {} }
    if type(vim.g.nvim_mcp_transient_state) == "string" and vim.g.nvim_mcp_transient_state ~= "" then
        local ok, decoded = pcall(vim.json.decode, vim.g.nvim_mcp_transient_state)
        if ok and type(decoded) == "table" then
            result = decoded
        end
    end
    local open = 0
    for _, win in ipairs(vim.api.nvim_list_wins()) do
        local ok, config = pcall(vim.api.nvim_win_get_config, win)
        if ok and config and config.relative ~= "" then
            open = open + 1
        end
    end
    local closed = 0
    if type(result.winids) == "table" then
        for _, win in ipairs(result.winids) do
            if not vim.api.nvim_win_is_valid(win) then
                closed = closed + 1
            end
        end
    end
    return {
        done = result.done == true,
        winids = result.winids or {},
        error = result.error,
        open_floats = open,
        closed_windows = closed,
    }
end

return M
