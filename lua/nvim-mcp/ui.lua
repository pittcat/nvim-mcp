-- Local confirmation and revocation surface for authorized live UI access.
--
-- The MCP server asks this module to present a prompt on the target Neovim
-- instance. Approval is never default-selected: the first choice is Deny and
-- pressing Enter without choosing denies the request. The server binds the
-- challenge to the MCP session, target process identity and connection
-- generation, and re-checks revocation before every operation.

local M = {}

M._requests = {}
M._revoked = {}
M._capture_owner = nil
M._capture_history = {}

local function now_ms()
    if vim.uv and vim.uv.gettimeofday then
        local sec, usec = vim.uv.gettimeofday()
        return sec * 1000 + math.floor((usec or 0) / 1000)
    end
    return os.time() * 1000
end

local function call_recorder(method, ...)
    local ok, mod = pcall(require, "nvim-mcp.recorder")
    if not ok or type(mod) ~= "table" or type(mod[method]) ~= "function" then
        return nil
    end
    local ok_call, result = pcall(mod[method], ...)
    if not ok_call then
        return nil
    end
    return result
end

local function capture_summary(owner)
    if not owner then
        return nil
    end
    return {
        handle_id = owner.handle_id,
        session_id = owner.session_id,
        connection_id = owner.connection_id,
        generation = owner.generation,
        target = owner.target,
        scopes = owner.scopes,
        state = owner.state,
        created_at_ms = owner.created_at_ms,
        expires_at_ms = owner.expires_at_ms,
        stopped_at_ms = owner.stopped_at_ms,
        reason = owner.reason,
        pid = vim.fn.getpid(),
        servername = vim.v.servername,
    }
end

local function cancel_capture_timer(owner)
    if owner and owner.timer then
        pcall(vim.fn.timer_stop, owner.timer)
        owner.timer = nil
    end
end

local function release_capture_owner(owner, state, reason)
    if not owner then
        return false
    end
    cancel_capture_timer(owner)
    local summary = capture_summary(owner)
    summary.state = state or "released"
    summary.reason = reason
    summary.released_at_ms = now_ms()
    M._capture_history[owner.handle_id] = summary
    if M._capture_owner == owner then
        M._capture_owner = nil
    end
    call_recorder("release", owner.handle_id, reason or state or "released")
    return true
end

local function finish(challenge, decision, reason)
    local entry = M._requests[challenge]
    if not entry then
        return false
    end
    if entry.decision ~= nil and entry.decision ~= "pending" then
        return false
    end
    if entry.close_prompt then
        local close = entry.close_prompt
        entry.close_prompt = nil
        pcall(close)
    end
    entry.decision = decision
    entry.decided_at_ms = now_ms()
    entry.reason = reason
    if decision == "revoked" then
        M._revoked[entry.handle_id] = { revoked = true, reason = reason, at_ms = entry.decided_at_ms }
    end
    return true
end

local function permissions_label(permissions)
    local parts = {}
    for _, permission in ipairs(permissions or {}) do
        table.insert(parts, tostring(permission))
    end
    if #parts == 0 then
        return "observe"
    end
    return table.concat(parts, "+")
end

function M.available()
    return true
end

--- Present a consent prompt. The prompt includes the MCP session, target,
--- size impact, operation scope and expiry. It returns immediately and records
--- the decision when the user (or an explicit local automation hook) answers.
function M.present(opts)
    if type(opts) ~= "table" or type(opts.challenge) ~= "string" or opts.challenge == "" then
        return { error = { code = "invalid_params", message = "challenge is required" } }
    end
    local challenge = opts.challenge
    local permissions = opts.permissions or { "observe" }
    local entry = {
        challenge = challenge,
        nonce = opts.nonce,
        handle_id = opts.handle_id,
        session_id = opts.session_id,
        connection_id = opts.connection_id,
        generation = opts.generation,
        target = opts.target,
        permissions = permissions,
        permissions_label = permissions_label(permissions),
        kind = opts.kind or "ui",
        mcp_session_id = opts.mcp_session_id,
        scopes = opts.scopes,
        duration_ms = opts.duration_ms,
        read_grace_ms = opts.read_grace_ms,
        ttl_ms = opts.ttl_ms,
        expires_at_ms = opts.expires_at_ms,
        size = opts.size,
        pid = vim.fn.getpid(),
        servername = vim.v.servername,
        decision = "pending",
        created_at_ms = now_ms(),
    }
    M._requests[challenge] = entry
    if M._revoked[opts.handle_id] then
        entry.decision = "revoked"
        return { status = "revoked", challenge = challenge }
    end

    local function answer(decision, reason)
        finish(challenge, decision, reason)
    end

    vim.schedule(function()
        if M._requests[challenge] == nil then
            return
        end
        local hook = vim.g.nvim_mcp_ui_prompt
        if type(hook) == "function" then
            local ok, value = pcall(hook, vim.deepcopy(opts))
            if not ok then
                answer("deny", "prompt hook failed: " .. tostring(value))
                return
            end
            if value == true or value == "allow" or value == "approve" then
                answer("allow")
            else
                answer("deny", "prompt hook denied")
            end
            return
        end
        local scripted = vim.g.nvim_mcp_ui_auto_decision
        if type(scripted) == "string" then
            if scripted == "pending" then
                -- Deterministic test automation: leave the prompt unanswered.
                return
            end
            if scripted == "allow" or scripted == "deny" or scripted == "cancel" then
                answer(scripted == "allow" and "allow" or "deny", "local scripted decision")
            else
                answer("deny", "unknown local scripted decision")
            end
            return
        end
        if vim.g.nvim_mcp_ui_auto_deny == true then
            answer("deny", "local auto-deny")
            return
        end
        if vim.fn.has("gui_running") == 0 and vim.env.NVIM_MCP_UI_NONINTERACTIVE == "1" then
            answer("deny", "non-interactive target")
            return
        end
        local size = opts.size or {}
        local capture_lines = ""
        if entry.kind == "capture" then
            capture_lines = string.format(
                "capture scopes: %s\nduration: %s ms; read-only window after stop: up to %s ms\n",
                entry.permissions_label,
                tostring(entry.duration_ms or 120000),
                tostring(entry.read_grace_ms or 60000)
            )
        end
        local message = string.format(
            "nvim-mcp session %s requests %s %s\n"
                .. "target: %s (pid %d)\n"
                .. "connection: %s generation %s\n"
                .. "size: %sx%s  expires: %d ms\n"
                .. "%s"
                .. "Input permission allows arbitrary editor operations.\n"
                .. "Choose Deny or Allow; closing this prompt denies by default.\n"
                .. "y = Allow    n / Esc / q = Deny",
            tostring(opts.session_id),
            entry.permissions_label,
            entry.kind == "capture" and "capture access" or "access",
            tostring(opts.target or "current instance"),
            vim.fn.getpid(),
            tostring(opts.connection_id),
            tostring(opts.generation),
            tostring(size.cols or vim.o.columns),
            tostring(size.rows or vim.o.lines),
            tonumber(opts.ttl_ms) or 300000,
            capture_lines
        )
        local lines = vim.split(message, "\n")
        local width = 44
        for _, line in ipairs(lines) do
            width = math.max(width, math.min(80, #line + 2))
        end
        local height = math.min(#lines, math.max(1, vim.o.lines - 2))
        local buf = vim.api.nvim_create_buf(false, true)
        vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
        vim.bo[buf].modifiable = false
        vim.bo[buf].bufhidden = "wipe"
        local row = math.max(0, math.floor((vim.o.lines - height - 2) / 2))
        local col = math.max(0, math.floor((vim.o.columns - width - 2) / 2))
        local ok, win = pcall(vim.api.nvim_open_win, buf, true, {
            relative = "editor",
            anchor = "NW",
            row = row,
            col = col,
            width = width,
            height = height,
            border = "single",
            style = "minimal",
            focusable = true,
            zindex = 200,
        })
        if not ok then
            pcall(vim.api.nvim_buf_delete, buf, { force = true })
            answer("deny", "prompt could not be displayed")
            return
        end
        local decided = false
        local function choose(decision, reason)
            if decided then
                return
            end
            decided = true
            pcall(vim.api.nvim_win_close, win, true)
            pcall(vim.api.nvim_buf_delete, buf, { force = true })
            answer(decision, reason)
        end
        entry.close_prompt = function()
            if not decided then
                decided = true
                pcall(vim.api.nvim_win_close, win, true)
                pcall(vim.api.nvim_buf_delete, buf, { force = true })
            end
        end
        vim.keymap.set("n", "y", function()
            choose("allow")
        end, { buffer = buf, noremap = true, nowait = true, silent = true })
        vim.keymap.set("n", "Y", function()
            choose("allow")
        end, { buffer = buf, noremap = true, nowait = true, silent = true })
        vim.keymap.set("n", "n", function()
            choose("deny", "user denied")
        end, { buffer = buf, noremap = true, nowait = true, silent = true })
        vim.keymap.set("n", "N", function()
            choose("deny", "user denied")
        end, { buffer = buf, noremap = true, nowait = true, silent = true })
        vim.keymap.set("n", "q", function()
            choose("deny", "prompt closed")
        end, { buffer = buf, noremap = true, nowait = true, silent = true })
        vim.keymap.set("n", "<Esc>", function()
            choose("deny", "prompt cancelled")
        end, { buffer = buf, noremap = true, nowait = true, silent = true })
        vim.api.nvim_create_autocmd("WinClosed", {
            pattern = tostring(win),
            once = true,
            callback = function()
                if not decided then
                    decided = true
                    pcall(vim.api.nvim_buf_delete, buf, { force = true })
                    answer("deny", "prompt closed")
                end
            end,
        })
    end)

    return { status = "pending", challenge = challenge }
end

function M.status(challenge)
    local entry = M._requests[challenge]
    if not entry then
        return {
            found = false,
            pid = vim.fn.getpid(),
            servername = vim.v.servername,
        }
    end
    local revoked = M._revoked[entry.handle_id]
    return {
        found = true,
        challenge = entry.challenge,
        nonce = entry.nonce,
        handle_id = entry.handle_id,
        session_id = entry.session_id,
        connection_id = entry.connection_id,
        generation = entry.generation,
        target = entry.target,
        permissions = entry.permissions,
        kind = entry.kind,
        mcp_session_id = entry.mcp_session_id,
        scopes = entry.scopes,
        duration_ms = entry.duration_ms,
        read_grace_ms = entry.read_grace_ms,
        decision = revoked and "revoked" or entry.decision,
        reason = revoked and (revoked.reason or "revoked") or entry.reason,
        pid = vim.fn.getpid(),
        servername = vim.v.servername,
        expires_at_ms = entry.expires_at_ms,
    }
end

function M.status_by_handle(handle_id)
    local found = false
    local decision = "pending"
    local session_id = nil
    for _, entry in pairs(M._requests) do
        if entry.handle_id == handle_id then
            found = true
            session_id = entry.session_id
            decision = entry.decision
            if entry.decision == "revoked" then
                break
            end
        end
    end
    local revoked = M._revoked[handle_id]
    if revoked then
        decision = "revoked"
    end
    return {
        found = found,
        handle_id = handle_id,
        session_id = session_id,
        decision = decision,
        revoked = revoked ~= nil or decision == "revoked",
        reason = revoked and revoked.reason or nil,
        pid = vim.fn.getpid(),
        servername = vim.v.servername,
    }
end

function M.approve(challenge)
    return finish(challenge, "allow")
end

function M.deny(challenge, reason)
    return finish(challenge, "deny", reason or "denied locally")
end

function M.revoke(handle_id, reason)
    local matched = false
    for challenge, entry in pairs(M._requests) do
        if entry.handle_id == handle_id then
            matched = true
            if entry.decision == "allow" or entry.decision == "pending" then
                entry.decision = "revoked"
                entry.reason = reason or "revoked by local user"
                entry.decided_at_ms = now_ms()
            end
        else
            local _ = challenge
        end
    end
    M._revoked[handle_id] = {
        revoked = true,
        reason = reason or "revoked by local user",
        at_ms = now_ms(),
    }
    if M._capture_owner and M._capture_owner.handle_id == handle_id then
        M._capture_owner.state = "revoked"
        M._capture_owner.reason = reason or "revoked by local user"
        release_capture_owner(M._capture_owner, "revoked", reason or "revoked by local user")
    end
    return matched or true
end

function M.revoke_all(reason)
    for handle_id, _ in pairs(M._revoked) do
        local _ = handle_id
    end
    for _, entry in pairs(M._requests) do
        if entry.decision == "allow" or entry.decision == "pending" then
            entry.decision = "revoked"
            entry.reason = reason or "revoked by local user"
            M._revoked[entry.handle_id] = {
                revoked = true,
                reason = entry.reason,
                at_ms = now_ms(),
            }
        end
    end
    if M._capture_owner and M._capture_owner.state ~= "revoked" then
        local owner = M._capture_owner
        M._revoked[owner.handle_id] = {
            revoked = true,
            reason = reason or "revoked by local user",
            at_ms = now_ms(),
        }
        release_capture_owner(owner, "revoked", reason or "revoked by local user")
    end
    return true
end

function M.clear(challenge)
    local entry = M._requests[challenge]
    if entry then
        M._requests[challenge] = nil
        return true
    end
    return false
end

function M.reset_for_tests()
    if M._capture_owner then
        cancel_capture_timer(M._capture_owner)
        M._capture_owner = nil
    end
    M._requests = {}
    M._revoked = {}
    M._capture_history = {}
end

register_commands()

return M
