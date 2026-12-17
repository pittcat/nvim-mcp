-- Real upstream mini.test fixture.
-- Requires the mini.test module on the runtimepath.
local T = MiniTest.new_set()

T['passes'] = function()
    MiniTest.expect.equality(1, 1)
end

T['fails'] = function()
    MiniTest.expect.equality(1, 2)
end

T['child process'] = function()
    local child = MiniTest.new_child_neovim()
    child.start()
    local pid = child.lua_get('vim.fn.getpid()')
    child.stop()
    MiniTest.expect.equality(type(pid), 'number')
    MiniTest.expect.equality(pid ~= vim.fn.getpid(), true)
end

return T
