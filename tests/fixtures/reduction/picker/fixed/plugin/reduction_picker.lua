if vim.g.loaded_reduction_picker then
  return
end
vim.g.loaded_reduction_picker = true
vim.api.nvim_create_user_command('ReductionPickerOpen', function()
  require('reduction_picker').open()
end, { nargs = 0 })
