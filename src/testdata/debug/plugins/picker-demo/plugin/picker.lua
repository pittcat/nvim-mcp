if vim.g.loaded_picker_demo then
    return
end
vim.g.loaded_picker_demo = true

local function open_from_args(opts)
    local picker = require('picker')
    if opts and opts.args and opts.args ~= '' then
        local ok, decoded = pcall(vim.json.decode, opts.args)
        if ok and type(decoded) == 'table' then
            picker.open(decoded)
            return
        end
    end
    picker.open()
end

vim.api.nvim_create_user_command('PickerOpen', open_from_args, { nargs = '?' })
vim.api.nvim_create_user_command('PickerClose', function()
    require('picker').close()
end, { nargs = 0 })
