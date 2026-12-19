-- Shared fixture for interactive prompt recovery tests.
--
-- The fixture keeps its counters in module locals so a caller that only has
-- the Lua chunk under test cannot change them through global variables.
local M = {}

local state = {
    updates = 0,
    prompt_sequence = 0,
    confirms = 0,
    confirm_choice = nil,
    scheduled_confirm = false,
    scheduled_second_prompt = false,
}

local function bump_prompt()
    state.prompt_sequence = state.prompt_sequence + 1
end

local function multi_line_message(name, lines)
    bump_prompt()
    local output = {}
    for index = 1, lines do
        table.insert(output, string.format("%s line %d/%d", name, index, lines))
    end
    vim.api.nvim_echo({ { table.concat(output, "\n"), "None" } }, true, {})
end

--- Simulate an update that finishes its state change before prompting.
function M.update()
    state.updates = state.updates + 1
    multi_line_message("update", 8)
    return state.updates
end

--- Simulate a multi-line message that always prompts again.
function M.message()
    multi_line_message("message", 8)
    return state.updates
end

--- Show a native confirmation selector (mode `r?`).
function M.confirm()
    bump_prompt()
    state.confirms = state.confirms + 1
    state.confirm_choice = vim.fn.confirm("Apply update?", "&Yes\n&No", 2)
    return state.confirm_choice
end

--- Show a native pager prompt (mode `rm`).
function M.pager()
    bump_prompt()
    vim.api.nvim_echo({ { "alpha\nbeta\ngamma", "None" } }, true, { prompt = true })
    return state.updates
end

--- Schedule a confirmation prompt after a delay without blocking the caller.
function M.schedule_confirm(delay_ms)
    state.scheduled_confirm = true
    vim.defer_fn(function()
        bump_prompt()
        state.confirms = state.confirms + 1
        state.confirm_choice = vim.fn.confirm("Apply update?", "&Yes\n&No", 2)
    end, delay_ms)
    return true
end

--- Simulate a user pressing Enter after a delay.
function M.schedule_enter(delay_ms)
    vim.defer_fn(function()
        vim.api.nvim_input("\r")
    end, delay_ms)
    return true
end

--- Run an update while a user Enter arrives after a delay.
function M.update_with_scheduled_enter(delay_ms)
    M.schedule_enter(delay_ms)
    return M.update()
end

--- Run an update while a confirmation prompt takes over after a delay.
function M.update_with_scheduled_confirm(delay_ms)
    state.scheduled_confirm = true
    vim.defer_fn(function()
        bump_prompt()
        state.confirms = state.confirms + 1
        state.confirm_choice = vim.fn.confirm("Apply update?", "&Yes\n&No", 2)
    end, delay_ms)
    return M.update()
end

--- Revoke the local plugin prompt grant after a delay.
function M.schedule_plugin_revoke(delay_ms)
    vim.defer_fn(function()
        local ok, ui = pcall(require, "nvim-mcp.ui")
        if ok and type(ui.configure_prompt_recovery) == "function" then
            ui.configure_prompt_recovery({ auto_dismiss = false })
        end
    end, delay_ms)
    return true
end

--- Run an update while the local plugin grant is revoked after a delay.
function M.update_with_scheduled_revoke(delay_ms)
    M.schedule_plugin_revoke(delay_ms)
    return M.update()
end

--- Schedule a second hit-enter prompt after a delay.
function M.schedule_message(delay_ms)
    state.scheduled_second_prompt = true
    vim.defer_fn(function()
        multi_line_message("second", 8)
    end, delay_ms)
    return true
end

function M.snapshot()
    return {
        updates = state.updates,
        prompt_sequence = state.prompt_sequence,
        confirms = state.confirms,
        confirm_choice = state.confirm_choice,
        scheduled_confirm = state.scheduled_confirm,
        scheduled_second_prompt = state.scheduled_second_prompt,
    }
end

--- Identity of the current prompt, including the fixture-local sequence.
function M.prompt_identity()
    local mode = vim.api.nvim_get_mode()
    return {
        mode = mode.mode,
        blocking = mode.blocking,
        mode1 = vim.fn.mode(1),
        statusmsg = tostring(vim.v.statusmsg or ""),
        window = vim.api.nvim_get_current_win(),
        buffer = vim.api.nvim_get_current_buf(),
        prompt_sequence = state.prompt_sequence,
    }
end

return M
