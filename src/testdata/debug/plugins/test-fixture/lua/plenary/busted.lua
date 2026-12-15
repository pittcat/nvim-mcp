-- Minimal busted-style runner used by the sandbox test-runner fixture.
-- It prints the same summary and failure markers that the Rust parser reads.
local M = {}

local pass_count = 0
local failures = {}

function M.describe(_name, fn)
    fn()
end

function M.it(name, fn)
    local ok, err = pcall(fn)
    if ok then
        pass_count = pass_count + 1
        print("Success ||| " .. name)
    else
        table.insert(failures, { name = name, err = tostring(err) })
        print("Fail ||| " .. name)
        print("  " .. tostring(err))
    end
end

function M.eq(actual, expected)
    if actual ~= expected then
        error(("eq did not hold: actual %s, expected %s"):format(tostring(actual), tostring(expected)), 2)
    end
end

function M.pending(name)
    print("Pending ||| " .. name)
end

function M.run(path)
    pass_count = 0
    failures = {}
    local env = setmetatable({
        describe = M.describe,
        it = M.it,
        eq = M.eq,
        pending = M.pending,
    }, { __index = _G })
    local chunk, load_err = loadfile(path, "t", env)
    if not chunk then
        print("Errors ||| load error")
        print("  " .. tostring(load_err))
        print("Success: 0")
        print("Failed : 0")
        print("Errors : 1")
        return
    end
    local ok, err = pcall(chunk)
    if not ok then
        table.insert(failures, { name = "load", err = tostring(err) })
        print("Fail ||| load")
        print("  " .. tostring(err))
    end
    print("Success: " .. pass_count)
    print("Failed : " .. #failures)
    print("Errors : 0")
end

vim.api.nvim_create_user_command("PlenaryBustedFile", function(opts)
    M.run(opts.args)
end, { nargs = 1 })

return M
