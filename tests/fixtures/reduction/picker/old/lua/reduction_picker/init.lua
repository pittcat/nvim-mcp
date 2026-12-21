-- Fixture picker with a narrow+Chinese Esc defect and an async callback defect.
local M = {}

local state = {
  open = false,
  win = nil,
  buf = nil,
  mode = 'list',
  query = '',
  items = { '中文', 'alpha', 'beta' },
  filtered = {},
  round = 0,
  pending = 0,
  awaiting_round = nil,
  async_errors = 0,
  width = 40,
}

local function emit_done(seq)
  vim.g.reduction_picker_done = {
    seq = seq,
    round = seq,
    closed = state.win == nil,
    callback_done = true,
    errors = vim.g.reduction_picker_errors or 0,
  }
end

local function finish_pending(seq)
  if state.awaiting_round == seq and state.pending == 0 then
    state.awaiting_round = nil
    emit_done(seq)
  end
end

local function close_window()
  if state.win and vim.api.nvim_win_is_valid(state.win) then
    pcall(vim.api.nvim_win_close, state.win, true)
  end
  if state.buf and vim.api.nvim_buf_is_valid(state.buf) then
    pcall(vim.api.nvim_buf_delete, state.buf, { force = true })
  end
  state.win = nil
  state.buf = nil
  state.open = false
  state.mode = 'list'
end

local function schedule_async_check()
  state.pending = state.pending + 1
  local win = state.win
  vim.defer_fn(function()
    local ok, err = xpcall(function()
      vim.api.nvim_win_set_cursor(win, { 1, 0 })
    end, debug.traceback)
    if not ok then
      state.async_errors = state.async_errors + 1
      vim.g.reduction_picker_errors = (vim.g.reduction_picker_errors or 0) + 1
      vim.g.reduction_picker_last_error = tostring(err)
    end
    state.pending = state.pending - 1
    if state.awaiting_round and state.pending == 0 then
      local seq = state.awaiting_round
      state.awaiting_round = nil
      emit_done(seq)
    end
  end, 25)
end

local function on_text_changed()
  if not state.open or state.mode ~= 'filter' then
    return
  end
  local lines = vim.api.nvim_buf_get_lines(state.buf, 0, 1, false)
  state.query = lines[1] or ''
  state.filtered = {}
  for _, item in ipairs(state.items) do
    if state.query == '' or item:find(state.query, 1, true) then
      table.insert(state.filtered, item)
    end
  end
  schedule_async_check()
end

local function enter_filter()
  if not state.open or state.buf == nil then
    return
  end
  state.mode = 'filter'
  state.query = ''
  vim.bo[state.buf].modifiable = true
  vim.api.nvim_buf_set_lines(state.buf, 0, -1, false, { '' })
  vim.api.nvim_win_set_cursor(state.win, { 1, 0 })
  vim.cmd('startinsert!')
end

local function finish_escape()
  pcall(vim.cmd, 'stopinsert')
  state.round = state.round + 1
  local seq = state.round
  state.awaiting_round = seq
  if vim.o.columns < 60 and state.query == '中文' then
    finish_pending(seq)
    return
  end
  close_window()
  finish_pending(seq)
end

function M.setup(opts)
  opts = opts or {}
  if opts.width then
    state.width = opts.width
  end
end

function M.open()
  if state.open and state.win and vim.api.nvim_win_is_valid(state.win) then
    vim.api.nvim_set_current_win(state.win)
    return state.win
  end
  vim.g.reduction_picker_errors = 0
  vim.g.reduction_picker_last_error = nil
  vim.g.reduction_picker_done = nil
  state.mode = 'list'
  state.query = ''
  state.round = 0
  state.pending = 0
  state.awaiting_round = nil
  state.async_errors = 0
  local buf = vim.api.nvim_create_buf(false, true)
  state.buf = buf
  vim.bo[buf].filetype = 'reduction_picker'
  vim.bo[buf].swapfile = false
  vim.api.nvim_buf_set_lines(buf, 0, -1, false, state.items)
  vim.bo[buf].modifiable = false
  local width = math.min(state.width, math.max(10, vim.o.columns - 2))
  local win = vim.api.nvim_open_win(buf, true, {
    relative = 'editor',
    anchor = 'NW',
    row = 1,
    col = 1,
    width = width,
    height = #state.items,
    border = 'single',
    style = 'minimal',
  })
  state.win = win
  state.open = true
  vim.keymap.set('n', '/', enter_filter, { buffer = buf, nowait = true })
  vim.keymap.set('i', '<Esc>', finish_escape, { buffer = buf, nowait = true })
  vim.keymap.set('n', '<Esc>', finish_escape, { buffer = buf, nowait = true })
  vim.api.nvim_create_autocmd('TextChangedI', {
    buffer = buf,
    callback = on_text_changed,
  })
  return win
end

function M.state()
  return {
    open = state.open,
    win = state.win,
    mode = state.mode,
    query = state.query,
    errors = state.async_errors,
  }
end

return M
