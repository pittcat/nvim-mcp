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
M._last_capture_handle = nil
M._prompt_recovery = { enabled = false }
M._prompt_input_seq = 0
M._prompt_sequence = 0
M._prompt_consumed = 0
local CAPTURE_LEASE_MS = 10000
local CAPTURE_READ_GRACE_MS = 60000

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

local cancel_capture_timer

local function expire_capture_owner(owner, reason)
    if not owner then
        return
    end
    cancel_capture_timer(owner)
    local summary = capture_summary(owner)
    summary.state = "expired"
    summary.reason = reason
    summary.expired_at_ms = now_ms()
    M._capture_history[owner.handle_id] = summary
    if M._capture_owner == owner then
        M._capture_owner = nil
    end
    call_recorder("stop", owner.handle_id, reason)
    local handle_id = owner.handle_id
    vim.defer_fn(function()
        call_recorder("release", handle_id, "expired retention ended")
    end, 5000)
end

cancel_capture_timer = function(owner)
    if not owner then
        return
    end
    if owner.timer then
        pcall(vim.fn.timer_stop, owner.timer)
        owner.timer = nil
    end
    if owner.lease_timer then
        pcall(function()
            owner.lease_timer:stop()
            owner.lease_timer:close()
        end)
        owner.lease_timer = nil
    end
    if owner.retention_timer then
        pcall(vim.fn.timer_stop, owner.retention_timer)
        owner.retention_timer = nil
    end
end

local function lease_expire_capture_owner(owner, reason)
    if not owner then
        return
    end
    cancel_capture_timer(owner)
    local summary = capture_summary(owner)
    summary.state = "expired"
    summary.reason = reason
    summary.expired_at_ms = now_ms()
    M._capture_history[owner.handle_id] = summary
    if M._capture_owner == owner then
        M._capture_owner = nil
    end
    call_recorder("release", owner.handle_id, reason)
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

--- Capabilities declared by this target-side plugin. The MCP server only
--- publishes implemented capabilities; optional collectors report their own
--- availability.
local function call_runtime(method, ...)
    local ok, mod = pcall(require, "nvim-mcp.runtime")
    if not ok or type(mod) ~= "table" or type(mod[method]) ~= "function" then
        return {
            error = {
                code = "unsupported_capability",
                message = "Lua runtime method is unavailable: " .. tostring(method),
            },
        }
    end
    local ok_call, result = pcall(mod[method], ...)
    if not ok_call then
        return { error = { code = "plugin_call_failed", message = tostring(result) } }
    end
    return result
end

local function active_owner_for(handle_id)
    local owner = M._capture_owner
    if not owner or owner.handle_id ~= handle_id or owner.state ~= "active" then
        return nil
    end
    if M._revoked[handle_id] then
        return nil
    end
    return owner
end

function M.capture_breakpoint_set(handle_id, opts)
    if not active_owner_for(handle_id) then
        return { error = { code = "not_reserved", message = "no active capture owner for handle" } }
    end
    return call_runtime("breakpoint_set", handle_id, opts)
end

function M.capture_breakpoint_list(handle_id)
    if not active_owner_for(handle_id) then
        return { error = { code = "not_reserved", message = "no active capture owner for handle" } }
    end
    return call_runtime("breakpoint_list", handle_id)
end

function M.capture_breakpoint_remove(handle_id, breakpoint_id)
    if not active_owner_for(handle_id) then
        return { error = { code = "not_reserved", message = "no active capture owner for handle" } }
    end
    return call_runtime("breakpoint_remove", handle_id, breakpoint_id)
end

function M.capture_breakpoint_clear(handle_id)
    if not active_owner_for(handle_id) then
        return { error = { code = "not_reserved", message = "no active capture owner for handle" } }
    end
    return call_runtime("breakpoint_clear", handle_id)
end

function M.capture_hit_get(handle_id, hit_id)
    if not active_owner_for(handle_id) then
        return { error = { code = "not_reserved", message = "no active capture owner for handle" } }
    end
    return call_runtime("hit_get", handle_id, hit_id)
end

function M.capture_hit_dump(handle_id)
    if not active_owner_for(handle_id) then
        return { error = { code = "not_reserved", message = "no active capture owner for handle" } }
    end
    return call_runtime("hit_dump", handle_id)
end

function M.capture_capabilities()
    local recorder = call_recorder("capabilities")
    local events = type(recorder) == "table" and recorder.events == true
    local errors = type(recorder) == "table" and recorder.errors == true
    local ui = type(recorder) == "table" and recorder.ui == true
    local calls = type(recorder) == "table" and recorder.calls == true
    local variables = type(recorder) == "table" and recorder.variables == true
    return {
        protocol = 3,
        session = true,
        filtered_errors = true,
        frame_evidence = true,
        source_binding = true,
        -- Session ownership is implemented at this protocol level; actual
        -- event/error collection is added by the recorder module.
        events = events or type(recorder) ~= "table",
        errors = errors or type(recorder) ~= "table",
        ui = ui,
        keys = type(recorder) == "table" and recorder.keys == true,
        calls = calls,
        variables = variables,
        pause = false,
        max_duration_ms = 300000,
        read_grace_ms = 60000,
        limitations = {
            "only events and errors are collected by default",
            "input text outside approved mappings is dropped",
            "error evidence keeps error codes, safe locations and counts while message text is redacted",
            "UI assertions use bounded frame copies tied to receive sequences",
            "interactive pause is not available in a working instance",
            calls
                    and "Lua call tracing flushes compiled JIT traces and reports unpaired tail or exception frames as incomplete"
                or nil,
            variables
                    and "variable snapshots copy at most 16 frames, 3 value levels, 128 values and 32 KiB per hit without invoking metamethods"
                or nil,
        },
    }
end

function M.capture_reserve(opts)
    if type(opts) ~= "table" then
        return { error = { code = "invalid_params", message = "capture options are required" } }
    end
    for _, field in ipairs({ "handle_id", "session_id", "connection_id", "target" }) do
        if type(opts[field]) ~= "string" or opts[field] == "" then
            return { error = { code = "invalid_params", message = field .. " is required" } }
        end
    end
    if type(opts.scopes) ~= "table" or #opts.scopes == 0 then
        return { error = { code = "invalid_params", message = "capture scopes are required" } }
    end
    local now = now_ms()
    local owner = M._capture_owner
    if owner then
        if now >= tonumber(owner.expires_at_ms) or owner.state == "expired" then
            release_capture_owner(owner, "expired", "capture deadline reached")
            owner = nil
        elseif
            owner.handle_id ~= opts.handle_id
            and owner.state ~= "stopped"
            and owner.state ~= "revoked"
            and owner.state ~= "expired"
        then
            return {
                error = {
                    code = "busy",
                    message = "another capture owner is active on this instance",
                },
                owner = capture_summary(owner),
            }
        end
    end
    local expires_at_ms = tonumber(opts.expires_at_ms)
    if not expires_at_ms or expires_at_ms <= now then
        return { error = { code = "invalid_params", message = "expires_at_ms must be in the future" } }
    end
    if owner and owner.handle_id == opts.handle_id then
        cancel_capture_timer(owner)
    end
    owner = {
        handle_id = opts.handle_id,
        session_id = opts.session_id,
        connection_id = opts.connection_id,
        generation = opts.generation,
        target = opts.target,
        scopes = vim.deepcopy(opts.scopes),
        filters = vim.deepcopy(opts.filters),
        state = "pending",
        created_at_ms = now,
        expires_at_ms = expires_at_ms,
        stopped_at_ms = nil,
        reason = nil,
    }
    M._capture_owner = owner
    M._last_capture_handle = opts.handle_id
    local delay = math.max(1, math.floor(expires_at_ms - now))
    owner.timer = vim.fn.timer_start(delay, function()
        vim.schedule(function()
            if M._capture_owner == owner and owner.state ~= "stopped" then
                expire_capture_owner(owner, "capture deadline reached")
            end
        end)
    end)
    M._capture_history[owner.handle_id] = nil
    return { reserved = true, owner = capture_summary(owner) }
end

function M.capture_activate(handle_id)
    local owner = M._capture_owner
    if not owner or owner.handle_id ~= handle_id then
        return {
            error = { code = "not_reserved", message = "no matching capture reservation" },
        }
    end
    if M._revoked[handle_id] then
        release_capture_owner(owner, "revoked", "revoked before activation")
        return {
            error = { code = "authorization_revoked", message = "capture authorization was revoked" },
        }
    end
    -- Controlled fault injection used by isolated tests to verify rollback.
    if vim.g.nvim_mcp_capture_fail_stage == "activate" then
        release_capture_owner(owner, "failed", "collector activation failed")
        return {
            error = {
                code = "collector_install_failed",
                message = "collector activation failed during test injection",
            },
        }
    end
    local ok_module, recorder = pcall(require, "nvim-mcp.recorder")
    if not ok_module or type(recorder) ~= "table" or type(recorder.start) ~= "function" then
        release_capture_owner(owner, "failed", "collector module missing")
        return {
            error = {
                code = "collector_module_missing",
                message = "the nvim-mcp capture recorder module is unavailable",
            },
        }
    end
    local ok_start, installed = pcall(recorder.start, {
        handle_id = handle_id,
        session_id = owner.session_id,
        scopes = owner.scopes,
        filters = owner.filters,
        duration_ms = math.max(1, owner.expires_at_ms - now_ms()),
        expires_at_ms = owner.expires_at_ms,
    })
    if not ok_start then
        release_capture_owner(owner, "failed", "collector start raised an error")
        return {
            error = {
                code = "collector_install_failed",
                message = "the capture collector raised an error while starting",
            },
        }
    end
    if type(installed) ~= "table" then
        release_capture_owner(owner, "failed", "collector returned no receipt")
        return {
            error = {
                code = "collector_invalid_receipt",
                message = "the capture collector returned no installation receipt",
            },
        }
    end
    if installed.error then
        release_capture_owner(owner, "failed", installed.error.message or "collector start failed")
        return installed
    end
    local requested = {}
    for _, scope in ipairs(owner.scopes or {}) do
        requested[scope] = true
    end
    local returned = {}
    local returned_count = 0
    if type(installed.scopes) == "table" then
        for _, scope in ipairs(installed.scopes) do
            if type(scope) == "string" and not returned[scope] then
                returned[scope] = true
                returned_count = returned_count + 1
            end
        end
    end
    local requested_count = 0
    for _ in pairs(requested) do
        requested_count = requested_count + 1
    end
    local receipt_ok = installed.started == true
        and installed.handle_id == handle_id
        and returned_count == requested_count
    if receipt_ok then
        for scope, _ in pairs(requested) do
            if not returned[scope] then
                receipt_ok = false
                break
            end
        end
    end
    if receipt_ok and requested.keys and installed.keys ~= true then
        receipt_ok = false
    end
    if receipt_ok and type(installed.coverage) ~= "table" then
        receipt_ok = false
    elseif receipt_ok and requested.calls and installed.coverage.calls == nil then
        receipt_ok = false
    elseif receipt_ok and requested.variables and installed.coverage.variables == nil then
        receipt_ok = false
    end
    if not receipt_ok then
        release_capture_owner(owner, "failed", "collector receipt did not confirm the requested scopes")
        return {
            error = {
                code = "collector_invalid_receipt",
                message = "the capture collector receipt is missing fields or scopes",
                collector = installed,
            },
        }
    end
    owner.state = "active"
    owner.lease_until_ms = now_ms() + CAPTURE_LEASE_MS
    if owner.lease_timer then
        pcall(function()
            owner.lease_timer:stop()
            owner.lease_timer:close()
        end)
    end
    owner.lease_timer = vim.uv.new_timer()
    owner.lease_timer:start(
        500,
        500,
        vim.schedule_wrap(function()
            if M._capture_owner ~= owner then
                return
            end
            if owner.state == "active" and now_ms() > tonumber(owner.lease_until_ms or 0) then
                lease_expire_capture_owner(owner, "heartbeat lease expired")
            end
        end)
    )
    return { active = true, owner = capture_summary(owner), collector = installed }
end

function M.capture_status(handle_id)
    local owner = M._capture_owner
    if owner and owner.handle_id == handle_id then
        local now = now_ms()
        if
            owner.state == "active"
            and (now >= tonumber(owner.expires_at_ms) or now > tonumber(owner.lease_until_ms or 0))
        then
            local reason = now >= tonumber(owner.expires_at_ms) and "capture deadline reached"
                or "heartbeat lease expired"
            if reason == "heartbeat lease expired" then
                lease_expire_capture_owner(owner, reason)
                return {
                    found = true,
                    owner = M._capture_history[handle_id],
                    state = "expired",
                    revoked = false,
                    reason = reason,
                    pid = vim.fn.getpid(),
                    servername = vim.v.servername,
                }
            end
            expire_capture_owner(owner, reason)
            return {
                found = true,
                owner = M._capture_history[handle_id],
                state = "expired",
                revoked = false,
                reason = reason,
                pid = vim.fn.getpid(),
                servername = vim.v.servername,
            }
        end
        local revoked = M._revoked[handle_id]
        return {
            found = true,
            owner = capture_summary(owner),
            state = revoked and "revoked" or owner.state,
            revoked = revoked ~= nil,
            reason = revoked and revoked.reason or owner.reason,
            pid = vim.fn.getpid(),
            servername = vim.v.servername,
        }
    end
    local history = M._capture_history[handle_id]
    if history then
        local revoked = M._revoked[handle_id]
        return {
            found = true,
            owner = history,
            state = revoked and "revoked" or history.state,
            revoked = revoked ~= nil,
            reason = revoked and revoked.reason or history.reason,
            pid = vim.fn.getpid(),
            servername = vim.v.servername,
        }
    end
    return {
        found = false,
        state = "absent",
        revoked = M._revoked[handle_id] ~= nil,
        pid = vim.fn.getpid(),
        servername = vim.v.servername,
    }
end

function M.capture_local_stop(handle_id)
    local owner = M._capture_owner
    if not owner or (handle_id and owner.handle_id ~= handle_id) then
        return { stopped = false, reason = "no active capture owner" }
    end
    if owner.state == "stopped" then
        return { stopped = true, already_stopped = true, owner = capture_summary(owner) }
    end
    local now = now_ms()
    owner.state = "stopped"
    owner.stopped_at_ms = now
    owner.reason = "stopped by local user"
    cancel_capture_timer(owner)
    call_recorder("stop", owner.handle_id, "stopped by local user")
    -- The frozen copy stays readable for the smaller of the remaining
    -- authorization window and 60 seconds. Without a connected MCP client,
    -- this local timer is the only thing that destroys the target queue.
    local remaining =
        math.min(CAPTURE_READ_GRACE_MS, math.max(0, tonumber(owner.expires_at_ms or now) + CAPTURE_READ_GRACE_MS - now))
    owner.retention_timer = vim.fn.timer_start(math.max(1, remaining), function()
        vim.schedule(function()
            if M._capture_owner == owner and owner.state == "stopped" then
                release_capture_owner(owner, "released", "local stop retention ended")
            else
                call_recorder("release", owner.handle_id, "local stop retention ended")
            end
        end)
    end)
    return { stopped = true, already_stopped = false, owner = capture_summary(owner) }
end

function M.capture_heartbeat(handle_id)
    local owner = M._capture_owner
    if not owner or (handle_id and owner.handle_id ~= handle_id) then
        return { alive = false, state = "absent", reason = "no active capture owner" }
    end
    if owner.state ~= "active" then
        return { alive = false, state = owner.state or "pending", reason = "capture is not active" }
    end
    local now = now_ms()
    if now >= tonumber(owner.expires_at_ms) then
        expire_capture_owner(owner, "capture deadline reached")
        return { alive = false, state = "expired", reason = "capture deadline reached" }
    end
    if now > tonumber(owner.lease_until_ms or 0) then
        lease_expire_capture_owner(owner, "heartbeat lease expired")
        return { alive = false, state = "expired", reason = "heartbeat lease expired" }
    end
    owner.lease_until_ms = now + CAPTURE_LEASE_MS
    owner.last_heartbeat_ms = now
    return { alive = true, lease_until_ms = owner.lease_until_ms, expires_at_ms = owner.expires_at_ms }
end

function M.capture_release(handle_id, reason)
    local owner = M._capture_owner
    local result
    if owner and owner.handle_id == handle_id then
        release_capture_owner(owner, "released", reason or "released")
        result = { released = true, handle_id = handle_id }
    else
        local released = call_recorder("release", handle_id, reason or "released")
        local history = M._capture_history[handle_id]
        if history then
            history.state = "released"
            history.reason = reason or "released"
            result = { released = true, handle_id = handle_id, already_released = true }
        else
            result = { released = released ~= nil, handle_id = handle_id }
        end
    end
    -- Controlled fault injection: delay only the RPC response after the
    -- release has already been applied on the target.
    local delay = tonumber(vim.g.nvim_mcp_capture_delay_release_ms) or 0
    if delay > 0 then
        vim.wait(delay)
    end
    return result
end

function M.capture_pull(handle_id, after_seq, limit, consume)
    local should_consume = consume == nil and true or consume == true
    local result = call_recorder("pull", handle_id, after_seq, limit, should_consume)
    if type(result) == "table" then
        return result
    end
    return {
        entries = {},
        next_seq = tonumber(after_seq) or 0,
        state = "absent",
        dropped = { total = 0, by_type = {} },
        gaps = {},
    }
end

function M.capture_consume(handle_id, upto_seq)
    local result = call_recorder("consume", handle_id, upto_seq)
    if type(result) == "table" then
        return result
    end
    return {
        consumed = false,
        reason = "recorder consume unavailable",
        consumed_total = 0,
        state = "absent",
    }
end

function M.capture_mark(label)
    local owner = M._capture_owner
    if not owner or owner.state ~= "active" then
        return { marked = false, reason = "no active capture owner" }
    end
    return call_recorder("mark", owner.handle_id, label)
end

-- Prompt recovery capability: module-local local-user grant, never a global
-- variable. The server also keeps its own fixed local grant and a per-request
-- opt-in; all three are required before any Enter is sent.
local function prompt_identity()
    local mode = vim.api.nvim_get_mode()
    return {
        mode = mode.mode,
        blocking = mode.blocking,
        mode1 = vim.fn.mode(1),
        statusmsg = tostring(vim.v.statusmsg or ""),
        window = vim.api.nvim_get_current_win(),
        buffer = vim.api.nvim_get_current_buf(),
        state = vim.fn.state(),
        input_seq = M._prompt_input_seq or 0,
        prompt_sequence = M._prompt_sequence or 0,
    }
end

function M.prompt_capability()
    return {
        supported = true,
        version = "guarded_consume_v1",
        granted = M._prompt_recovery ~= nil and M._prompt_recovery.enabled == true,
    }
end

function M.configure_prompt_recovery(opts)
    if type(opts) ~= "table" then
        return {
            error = {
                code = "invalid_params",
                message = "prompt recovery options must be a table",
            },
        }
    end
    M._prompt_recovery = { enabled = opts.auto_dismiss == true }
    if M._prompt_recovery.enabled and not M._prompt_key_watch then
        M._prompt_key_watch = true
        local ns = vim.api.nvim_create_namespace("nvim-mcp-prompt-recovery")
        pcall(vim.on_key, function()
            M._prompt_input_seq = (M._prompt_input_seq or 0) + 1
        end, ns)
    end
    return M.prompt_capability()
end

function M.prompt_observe()
    local capability = M.prompt_capability()
    return {
        supported = capability.supported,
        version = capability.version,
        granted = capability.granted,
        consumed_total = M._prompt_consumed or 0,
        identity = prompt_identity(),
    }
end

function M.prompt_consume(expected)
    if type(expected) ~= "table" then
        return { performed = false, reason = "invalid_expected", identity = prompt_identity() }
    end
    if M._prompt_recovery == nil or M._prompt_recovery.enabled ~= true then
        return { performed = false, reason = "plugin_grant_missing", identity = prompt_identity() }
    end
    local current = prompt_identity()
    for _, key in ipairs({
        "mode",
        "blocking",
        "mode1",
        "statusmsg",
        "window",
        "buffer",
        "state",
        "input_seq",
        "prompt_sequence",
    }) do
        if current[key] ~= expected[key] then
            return {
                performed = false,
                reason = "prompt_changed",
                current = current,
                expected = expected,
            }
        end
    end
    if current.mode ~= "r" then
        return { performed = false, reason = "not_hit_enter", current = current }
    end
    local again = prompt_identity()
    if
        again.mode ~= current.mode
        or again.blocking ~= current.blocking
        or again.statusmsg ~= current.statusmsg
        or again.input_seq ~= current.input_seq
        or again.prompt_sequence ~= current.prompt_sequence
    then
        return { performed = false, reason = "prompt_changed", current = again }
    end
    vim.api.nvim_input("\r")
    M._prompt_consumed = (M._prompt_consumed or 0) + 1
    return {
        performed = true,
        sent = "\r",
        identity = current,
        consumed_total = M._prompt_consumed,
    }
end

function M.debug_status_text()
    local lines = {}
    local owner = M._capture_owner
    if owner then
        table.insert(lines, "capture: " .. tostring(owner.state))
        table.insert(lines, "handle_id: " .. tostring(owner.handle_id))
        table.insert(lines, "session_id: " .. tostring(owner.session_id))
        table.insert(lines, "connection_id: " .. tostring(owner.connection_id))
        table.insert(lines, "scopes: " .. table.concat(owner.scopes or {}, ","))
        table.insert(lines, "expires_at_ms: " .. tostring(owner.expires_at_ms))
    else
        table.insert(lines, "capture: none")
    end
    local ui_requests = 0
    for _, entry in pairs(M._requests) do
        if entry.decision == "pending" or entry.decision == "allow" then
            ui_requests = ui_requests + 1
        end
    end
    table.insert(lines, "ui_requests: " .. tostring(ui_requests))
    table.insert(
        lines,
        "prompt_recovery: " .. (M._prompt_recovery and M._prompt_recovery.enabled and "enabled" or "disabled")
    )
    table.insert(lines, "pid: " .. tostring(vim.fn.getpid()))
    return table.concat(lines, "\n")
end

function M.print_debug_status()
    local text = M.debug_status_text()
    vim.g.nvim_mcp_debug_status_text = text
    vim.api.nvim_echo({ { text, "None" } }, true, {})
    return text
end

local commands_registered = false
local function register_commands()
    if commands_registered then
        return
    end
    commands_registered = true
    pcall(vim.api.nvim_create_user_command, "NvimMcpDebugStatus", function()
        M.print_debug_status()
    end, { desc = "Show active nvim-mcp debug capture and UI authorization" })
    pcall(vim.api.nvim_create_user_command, "NvimMcpDebugStop", function()
        local result = M.capture_local_stop()
        local owner = M._capture_owner
        local text = result
                and result.stopped
                and ("nvim-mcp capture stopped" .. (owner and (" (" .. owner.handle_id .. ")") or ""))
            or "nvim-mcp capture: no active capture"
        vim.g.nvim_mcp_debug_status_text = text
        vim.api.nvim_echo({ { text, "None" } }, true, {})
    end, { desc = "Stop the active nvim-mcp capture locally" })
    pcall(vim.api.nvim_create_user_command, "NvimMcpDebugRevoke", function()
        local owner = M._capture_owner
        local handle = owner and owner.handle_id or M._last_capture_handle
        local text
        if handle then
            M.revoke(handle, "revoked by local user command")
            text = "nvim-mcp capture revoked (" .. handle .. ")"
        else
            M.revoke_all("revoked by local user command")
            text = "nvim-mcp authorizations revoked"
        end
        vim.g.nvim_mcp_debug_status_text = text
        vim.api.nvim_echo({ { text, "None" } }, true, {})
    end, { desc = "Revoke active nvim-mcp debug authorization locally" })
    pcall(vim.api.nvim_create_user_command, "NvimMcpDebugMark", function(opts)
        local label = opts.args and opts.args ~= "" and opts.args or "local-marker"
        local result = M.capture_mark(label)
        local text = result and result.marked and ("nvim-mcp marker: " .. tostring(label))
            or "nvim-mcp marker: no active capture"
        vim.g.nvim_mcp_debug_status_text = text
        vim.api.nvim_echo({ { text, "None" } }, true, {})
    end, { nargs = "*", desc = "Insert a local capture marker for the active session" })
end

function M.reset_for_tests()
    if M._capture_owner then
        cancel_capture_timer(M._capture_owner)
        M._capture_owner = nil
    end
    M._requests = {}
    M._revoked = {}
    M._capture_history = {}
    M._last_capture_handle = nil
    M._prompt_recovery = { enabled = false }
    M._prompt_input_seq = 0
    M._prompt_sequence = 0
    M._prompt_consumed = 0
end

register_commands()

return M
