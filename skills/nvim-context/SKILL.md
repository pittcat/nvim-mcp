---
name: nvim-context
description: Explain the current cursor, selection or unsaved buffer content in the connected Neovim instance with buffer IDs and exact line ranges. Use when the user asks what is under the cursor, what is selected, what changed but is not saved, or asks for a code explanation that must match the editor. Do not use for editor configuration faults (use nvim-debug) or connection setup (use nvim-mcp).
---

# Read context from the editor

This skill reads the live buffer, not the file on disk. Unsaved changes only
appear when the buffer is read by ID.

Read `references/connection-safety.md` first. It defines instance selection,
the read-only default and the resource fallback.

## Workflow

1. **Identify the instance and buffer.** Call `debug_get_environment` for the
   connection. It returns the current buffer, window, cursor, mode, working
   directory and the buffer modified state.
2. **Locate other buffers.** Call `list_buffers` to list open buffers with
   names and line counts. Pick the buffer by name and line count, or by buffer
   ID when the user names one.
3. **Read by buffer ID.** Call `read` with:

   ```json
   {
     "connection_id": "<id>",
     "document": { "buffer_id": 3 },
     "start": 40,
     "end": 60
   }
   ```

   `start` is 0-based and inclusive; `end` is 0-based and exclusive; `-1`
   means end of buffer. Prefer the buffer ID over a path so the read reflects
   unsaved content. Only fall back to a path when the buffer is not open.
4. **Read the selection.** Selection marks are not part of every read tool.
   When the user asks about a visual selection, read the marks with a
   constrained `exec_lua` snippet and state the coordinate convention:

   ```lua
   local start = vim.fn.getpos("'<")
   local finish = vim.fn.getpos("'>")
   return {
     start_line = start[2] - 1,
     start_col = start[3] - 1,
     end_line = finish[2] - 1,
     end_col = finish[3],
   }
   ```

   `getpos` returns 1-based line and byte column values; the returned values
   above are converted to the zero-based, half-open convention used by
   `read`. Column values are byte offsets, not display cells. If the marks are
   not set, or the selection was made in another client, report the range as
   unknown instead of guessing.
5. **Report precisely.** Name the buffer (ID, name, modified state), the exact
   line range, and whether the content is saved or modified. Quote only the
   lines needed for the explanation.

## Unsaved content

- `read` with `buffer_id` returns the current buffer text, including unsaved
  changes.
- A modified buffer whose name is empty is a scratch buffer; say so instead of
  treating it as a file.
- Do not save, reload or switch buffers to make a read easier.

## Several instances

When two instances edit a file with the same name, compare the working
directory, buffer name, line count and modified state from
`debug_get_environment`. If only one instance has unsaved changes and the user
asked about those changes, use it and say why. Otherwise ask; never merge
content from two instances.

## Missing resources

If `nvim-connections://` is unavailable, discover the target with
`get_targets`, connect with `connect` or `connect_tcp`, then continue with
`debug_get_environment` and `read`. Report that the resource listing was not
available.

## Limits

- Long files must be read in ranges; do not dump the whole buffer.
- A range is a line range in the buffer, not a byte range in the file.
- Cursor reads return zero-based row and column values; state that convention
  when quoting them.
- The read tools do not evaluate LSP semantics; for diagnostics use
  `nvim-lsp-debug`.
