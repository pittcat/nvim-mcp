-- Minimal mini.test-compatible runner used by the sandbox test-runner
-- fixture. Test files return a table of named functions.
local M = {}

function M.run_file(path)
    local ok, tests = pcall(dofile, path)
    local passed, failures, skipped = 0, {}, 0
    if not ok then
        table.insert(failures, { name = "load", output = tostring(tests) })
        tests = {}
    end
    local names = {}
    for name in pairs(tests) do
        table.insert(names, name)
    end
    table.sort(names)
    for _, name in ipairs(names) do
        local fn = tests[name]
        if type(fn) == "function" then
            local success, err = pcall(fn)
            if success then
                passed = passed + 1
            else
                table.insert(failures, { name = name, output = tostring(err) })
            end
        elseif fn == "skip" then
            skipped = skipped + 1
        end
    end
    print("Tests finished:")
    print(("- %d pass, %d fail, %d skip"):format(passed, #failures, skipped))
    for _, failure in ipairs(failures) do
        print("FAIL ||| " .. failure.name)
        print("  " .. failure.output)
    end
    return { pass = passed, fail = #failures, skip = skipped }
end

return M
