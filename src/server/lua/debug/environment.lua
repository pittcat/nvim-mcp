-- Instance identity and message history. Read-only: nothing is changed.
local params = vim.json.decode(...)
local warnings = {}

local function opt(value)
    if value == nil or value == vim.NIL then
        return nil
    end
    return value
end

local function launch_options()
    local options = { clean = false, listen = nil, startup_commands = 0 }
    for index, arg in ipairs(vim.v.argv) do
        if arg == "--clean" then
            options.clean = true
        elseif arg == "--listen" and vim.v.argv[index + 1] then
            options.listen = vim.v.argv[index + 1]
        elseif arg == "-c" or arg == "--cmd" then
            options.startup_commands = options.startup_commands + 1
        end
    end
    return options
end

local function environment()
    local version = vim.version()
    local win = vim.api.nvim_get_current_win()
    local buf = vim.api.nvim_get_current_buf()
    local row, col = unpack(vim.api.nvim_win_get_cursor(win))
    local entry = vim.fn.expand("$MYVIMRC")
    if entry == "" or entry == "$MYVIMRC" then
        entry = nil
    end
    local entry_source = entry and "$MYVIMRC" or nil
    if not entry then
        -- $MYVIMRC is not set for every start-up; the launch arguments tell
        -- which entry was requested.
        for index, arg in ipairs(vim.v.argv) do
            if arg == "-u" and vim.v.argv[index + 1] then
                entry = vim.v.argv[index + 1]
                entry_source = "vim.v.argv (-u)"
            elseif arg == "--clean" then
                entry_source = "vim.v.argv (--clean)"
            end
        end
    end
    local launch = launch_options()

    local data = {
        pid = vim.fn.getpid(),
        version = {
            major = version.major,
            minor = version.minor,
            patch = version.patch,
            prerelease = version.prerelease and true or false,
            string = tostring(version),
        },
        config = {
            root = vim.fn.stdpath("config"),
            entry = entry,
            entry_known = entry ~= nil,
            entry_source = entry_source,
            -- The raw argv is not reported by default: it can contain
            -- unrelated paths or sensitive values from start-up commands.
            launch = {
                clean = launch.clean,
                listen = launch.listen ~= nil,
                startup_commands = launch.startup_commands,
            },
        },
        cwd = vim.fn.getcwd(),
        tabpage = vim.api.nvim_get_current_tabpage(),
        window = {
            id = win,
            width = vim.api.nvim_win_get_width(win),
            height = vim.api.nvim_win_get_height(win),
        },
        buffer = {
            id = buf,
            name = vim.api.nvim_buf_get_name(buf),
            filetype = vim.bo[buf].filetype,
            buftype = vim.bo[buf].buftype,
            modified = vim.bo[buf].modified,
            line_count = vim.api.nvim_buf_line_count(buf),
        },
        cursor = { row = row - 1, col = col },
        mode = vim.api.nvim_get_mode().mode,
        capabilities = {
            lsp = vim.lsp ~= nil,
            treesitter = vim.treesitter ~= nil,
            lua_jit = jit ~= nil,
            health = vim.health ~= nil,
            uv = vim.uv ~= nil,
            nvim_0_11 = vim.fn.has("nvim-0.11") == 1,
        },
        source = "observed",
        basis = "vim.fn, vim.api and recognised start-up options of the target process",
    }
    return { data = data, warnings = warnings }
end

local MAX_LINES = 2000

local function messages()
    local output = vim.api.nvim_exec2("messages", { output = true }).output or ""
    local all = vim.split(output, "\n", { plain = true })
    local lines = {}
    for _, line in ipairs(all) do
        if line ~= "" then
            table.insert(lines, 1, line)
        end
    end
    local truncated = #lines > MAX_LINES
    if truncated then
        for _ = 1, #lines - MAX_LINES do
            table.remove(lines)
        end
        table.insert(warnings, ("message history was truncated to the newest %d lines"):format(MAX_LINES))
    end
    return {
        data = {
            lines = lines,
            truncated = truncated,
            source = "observed",
            basis = ":messages output; lines are kept verbatim and no level is guessed",
        },
        warnings = warnings,
    }
end

local op = opt(params.op) or "environment"
if op == "environment" then
    return environment()
elseif op == "messages" then
    return messages()
end
return { error = { code = "invalid_params", message = "unknown op: " .. tostring(op) } }
