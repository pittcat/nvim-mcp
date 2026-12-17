-- Mini.test event runner used by debug_run_tests and replay test steps.
-- Runs inside a separate headless Neovim process. The upstream reporter
-- callbacks (start/update/finish) drive a line-delimited JSON event file; the
-- process stdout stays diagnostic only.

local params = vim.json.decode(table.concat(vim.fn.readfile(vim.env.NVIM_MCP_MINI_PARAMS), "\n"))
local events_path = vim.env.NVIM_MCP_MINI_EVENTS
local run_id = params.run_id

local event_file, open_error = io.open(events_path, "w")
if not event_file then
    io.stderr:write("mini runner: cannot open event file: " .. tostring(open_error) .. "\n")
    vim.cmd("cquit 2")
end

local seq = 0
local finished = false
local function close_events()
    if event_file and not finished then
        finished = true
        pcall(function()
            event_file:flush()
            event_file:close()
        end)
    end
end

local function emit(event)
    if not event_file or finished then
        return
    end
    seq = seq + 1
    event.version = 1
    event.run_id = run_id
    event.seq = seq
    local ok, encoded = pcall(vim.json.encode, event)
    if not ok then
        encoded = vim.json.encode({
            version = 1,
            run_id = run_id,
            seq = seq,
            type = "error",
            stage = "encode",
            message = tostring(encoded),
        })
    end
    event_file:write(encoded .. "\n")
    event_file:flush()
end

local function fail_exit(stage, message, extra)
    local event = { type = "error", stage = stage, message = tostring(message) }
    if extra then
        for key, value in pairs(extra) do
            event[key] = value
        end
    end
    pcall(emit, event)
    close_events()
    io.stderr:write("mini runner " .. stage .. ": " .. tostring(message) .. "\n")
    vim.cmd("cquit 2")
end

local scope = params.scope or "file"
local verified_source = vim.env.NVIM_MCP_MINI_VERIFIED_SOURCE
local selected_source = vim.env.NVIM_MCP_MINI_SELECTED_SOURCE
local function verify_verified_copy()
    if not verified_source or verified_source == "" then
        return
    end
    local files = vim.api.nvim_get_runtime_file("lua/mini/test.lua", false)
    local selected = files[1]
    if not selected then
        fail_exit(
            "verify",
            "runner_invalid: mini.test module is not available on runtimepath",
            { reason = "runner_invalid" }
        )
    end
    local function resolve(path)
        return vim.fn.resolve(vim.fn.fnamemodify(path, ":p"))
    end
    if selected_source and selected_source ~= "" and resolve(selected) ~= resolve(selected_source) then
        fail_exit(
            "verify",
            "runner_invalid: runtimepath now selects "
                .. tostring(selected)
                .. " instead of verified "
                .. tostring(selected_source),
            { reason = "runner_invalid" }
        )
    end
    local function read(path)
        local file = io.open(path, "rb")
        if not file then
            return nil
        end
        local data = file:read("*a")
        file:close()
        return data
    end
    if read(selected) ~= read(verified_source) then
        fail_exit(
            "verify",
            "runner_invalid: selected mini.test changed after verification",
            { reason = "runner_invalid" }
        )
    end
end

local function setup()
    verify_verified_copy()
    local mt
    if verified_source and verified_source ~= "" then
        local chunk, loaderr = loadfile(verified_source, "t")
        if not chunk then
            fail_exit(
                "verify",
                "runner_invalid: cannot load verified mini.test: " .. tostring(loaderr),
                { reason = "runner_invalid" }
            )
        end
        local loaded, mod = pcall(chunk)
        if not loaded or type(mod) ~= "table" then
            fail_exit(
                "verify",
                "runner_invalid: verified mini.test failed to load: " .. tostring(mod),
                { reason = "runner_invalid" }
            )
        end
        mt = mod
        package.loaded["mini.test"] = mt
        package.preload["mini.test"] = function()
            return mt
        end
    else
        local ok, mod = pcall(require, "mini.test")
        if not ok then
            fail_exit("startup", "require mini.test failed: " .. tostring(mod))
        end
        mt = mod
    end
    if type(mt.collect) ~= "function" or type(mt.execute) ~= "function" then
        fail_exit("startup", "mini.test has no collect/execute")
    end
    -- Preserve a project setup() (M02); only initialize on demand.
    if _G.MiniTest == nil then
        local setup_ok, setup_err = pcall(mt.setup, {})
        if not setup_ok then
            fail_exit("setup", tostring(setup_err))
        end
    end
    return mt
end

local mt = setup()

-- Wrap the public skip before collection and restore on exit (KTD4).
local original_skip = mt.skip
local skipped_cases = {}
if type(original_skip) == "function" then
    mt.skip = function(msg)
        local current_case = mt.current and mt.current.case
        if current_case ~= nil then
            local exec = current_case.exec
            local exec_state = type(exec) == "table" and tostring(exec.state or "") or ""
            -- Upstream only honours skip in the test body and pre_case hooks
            -- (pre_case is re-raised as skip during the test body). Skip calls
            -- in pre_once/post_case/post_once are swallowed by upstream.
            if exec_state == "Executing test" then
                skipped_cases[current_case] = msg or "Skip test"
            end
        end
        return original_skip(msg)
    end
end
local function restore_skip()
    if type(original_skip) == "function" then
        mt.skip = original_skip
    end
end

local function case_string_id(case)
    local desc = table.concat(case.desc, " | ")
    if #case.args == 0 then
        return desc
    end
    local args = vim.inspect(case.args, { newline = "", indent = "" })
    return ("%s + args %s"):format(desc, args)
end

local function normalize_file(path)
    if type(path) ~= "string" or path == "" then
        return ""
    end
    if path:sub(1, 1) == "@" then
        path = path:sub(2)
    end
    return vim.fn.fnamemodify(path, ":p")
end

local find_files
if scope == "suite" then
    find_files = function()
        return vim.fn.globpath("tests", "**/test_*.lua", true, true)
    end
else
    -- Match upstream run_file(): use the cwd-relative form for case ids.
    local relative = vim.fn.fnamemodify(params.file, ":p:.")
    find_files = function()
        return { relative }
    end
end

local collect_ok, cases = pcall(mt.collect, { find_files = find_files })
if not collect_ok then
    restore_skip()
    local source = params.file or "tests"
    local message = tostring(cases)
    local quoted = message:match('Sourcing "([^"]+)"')
    if quoted then
        source = quoted
    end
    fail_exit("collect", message, { source = source, file = params.file })
end

local selection_reason = nil
if scope == "case" then
    local wanted = params.case_id
    local matches = {}
    for _, case in ipairs(cases) do
        if case_string_id(case) == wanted then
            table.insert(matches, case)
        end
    end
    if #matches == 0 then
        cases = {}
        selection_reason = "no_match"
    elseif #matches > 1 then
        local candidates = {}
        for _, case in ipairs(matches) do
            local info = debug.getinfo(case.test)
            table.insert(candidates, {
                id = case_string_id(case),
                file = info and normalize_file(info.source) or nil,
                line = info and info.linedefined or nil,
            })
        end
        restore_skip()
        fail_exit("selection", "ambiguous case_id: " .. tostring(wanted), {
            reason = "ambiguous_case_id",
            case_id = wanted,
            candidates = candidates,
        })
    else
        cases = matches
    end
elseif scope == "at_location" then
    local wanted_file = normalize_file(params.file)
    local wanted_line = tonumber(params.line)
    local matches = {}
    for _, case in ipairs(cases) do
        local info = debug.getinfo(case.test)
        if
            info
            and wanted_line
            and info.linedefined <= wanted_line
            and wanted_line <= info.lastlinedefined
        then
            local source = normalize_file(info.source)
            local short = normalize_file(info.short_src)
            if source == wanted_file or short == wanted_file then
                table.insert(matches, case)
            end
        end
    end
    if #matches == 0 then
        cases = {}
        selection_reason = "no_match"
    else
        cases = matches
    end
elseif scope == "suite" then
    if #cases == 0 then
        selection_reason = "zero_cases"
    end
end

local total = #cases
local function case_meta(index, case)
    local info = debug.getinfo(case.test)
    return {
        index = index,
        id = case_string_id(case),
        desc = case.desc,
        args = case.args,
        file = info and normalize_file(info.source) or nil,
        line = info and info.linedefined or nil,
        last_line = info and info.lastlinedefined or nil,
    }
end

local function snapshot(case_num, case)
    local exec = case.exec
    local fails = type(exec) == "table" and exec.fails or {}
    local notes = type(exec) == "table" and exec.notes or {}
    local state = type(exec) == "table" and exec.state or ""
    local skip_reason = skipped_cases[case]
    local is_skip = skip_reason ~= nil and #fails == 0
    return {
        type = "update",
        index = case_num,
        id = case_string_id(case),
        desc = case.desc,
        args = case.args,
        state = state,
        fails = fails,
        notes = notes,
        skip = is_skip,
        skip_reason = is_skip and tostring(skip_reason) or nil,
    }
end

local reporter = {}
reporter.start = function(all_cases)
    local meta = {}
    for index, case in ipairs(all_cases) do
        meta[index] = case_meta(index, case)
    end
    emit({
        type = "start",
        total = #all_cases,
        cases = meta,
        scope = scope,
        reason = selection_reason,
        selector = {
            file = params.file,
            case_id = params.case_id,
            line = params.line,
        },
    })
end

reporter.update = function(case_num)
    local case = cases[case_num]
    if case == nil then
        return
    end
    emit(snapshot(case_num, case))
end

reporter.finish = function()
    emit({ type = "finish", total = total })
    local has_fails = false
    for _, case in ipairs(cases) do
        local fails = type(case.exec) == "table" and case.exec.fails or {}
        if #fails > 0 then
            has_fails = true
        end
    end
    restore_skip()
    close_events()
    if has_fails then
        vim.cmd("silent! cquit 1")
    else
        vim.cmd("silent! qa!")
    end
end

-- mini.nvim v0.18.0 returns from execute() without reporter callbacks when
-- there are no cases. Emit the same start/finish events directly so zero or
-- unmatched selections still terminate and report their reason.
if total == 0 then
    reporter.start(cases)
    reporter.finish()
    return
end

local execute_ok, execute_err = pcall(mt.execute, cases, { reporter = reporter })
if not execute_ok then
    restore_skip()
    fail_exit("execute", tostring(execute_err))
end
