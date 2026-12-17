# PickerDemo

A small Neovim plugin used as the example project for the plugin-development
skill. It opens a floating picker with a single border.

## Public behavior

- `:PickerOpen` (and `require('picker').open(opts)`) opens one floating
  picker anchored in the editor. Calling it again while open focuses the same
  picker; it never creates a second plugin float.
- `:PickerClose` (and `require('picker').close()`) closes the picker. Calling
  it when the picker is closed is a silent no-op. Closing restores focus to the
  window that opened the picker.
- The default dataset is `alpha`, `beta`, `中文`, `🙂`. `require('picker').setup({ items = ... })`
  replaces it; an empty dataset shows `No matches`.
- The default window size fits the default 80x24 editor. Shrinking the editor
  while the picker is open keeps the single border inside the visible area;
  enlarging it again preserves the current query and selection.
- In list mode:
  - `j` moves the selection down and stops at the last item;
  - `k` moves up and stops at the first item;
  - `<CR>` selects the highlighted item, calls `on_select(item)` once with the
    full original string, and closes;
  - `q` or `<Esc>` closes the picker.
- `/` enters live filtering. While filtering, printable keys edit the query
  line (including `q`), the matching items update asynchronously or
  synchronously, and `<Esc>` returns to list mode. An empty match shows
  `No matches` and clears the selection; clearing the query restores all
  items. `<CR>` in filtering selects the highlighted match when one exists.
- Optional async data sources use `setup({ fetch = function(query, callback) ... end })`.
  Only the latest query may update the picker; stale callbacks are ignored.
  `require('picker').set_query(query)` and `require('picker').state()` are
  available for scripts and tests.
- Optional callbacks: `on_select(item)` and `on_close()`.
- The plugin only touches its own window, buffer, namespace and autocmd group.
  Other floating windows, extmark namespaces and the original window's
  mappings, buffers and focus are left alone. Opening and closing ten times
  leaves no picker buffers or plugin autocommands behind.

## Layout

- The floating window uses `border: single`, `relative: editor` and a fixed
  palette (`PickerDemoNormal` / `PickerDemoSelection`). Colors do not depend on
  the user's theme.
- While filtering, the first line is the live query and the remaining lines
  are the matching items (or `No matches`). In list mode the lines are only
  the visible items, scrolled so the highlighted item is visible.
- The highlighted item is marked with an extmark in the plugin namespace.
