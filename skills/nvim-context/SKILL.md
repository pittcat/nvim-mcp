---
name: nvim-context
description: Explain the current cursor, selection or unsaved buffer content in the connected Neovim instance with buffer IDs and exact line ranges. Use when the user asks what is under the cursor, what is selected, what changed but is not saved, or asks for a code explanation that must match the editor. Do not use for editor configuration faults (use nvim-debug) or connection setup (use nvim-mcp).
---

# Read context from the editor

This skill reads the live buffer, not the file on disk. Unsaved changes only
appear when the buffer is read by ID.

Read `references/connection-safety.md` first. It defines instance selection,
the read-only default and the resource fallback. For quickfix/review lists,
review marks, remote hosts or temporary observation read
`references/connection-operations.md` before acting.

## One-call snapshot

When the server exposes `get_context`, prefer it for cursor, selection,
unsaved-state, scope and diagnostic-summary questions. One call returns a
versioned snapshot: buffer ID, path, name, modified state and changedtick;
zero-based cursor line and UTF-8 byte column; the active visual selection;
per-severity diagnostic counts; the attached Tree-sitter ancestor scope chain;
and warnings. Pass the returned `expected` object to a later `read` or
`navigate` call to guard the exact revision you observed.

By default no buffer text is included. Pass `include_text: true` (with
optional `max_lines` and `max_bytes`) only when the answer needs bounded live
text; report truncation from `truncated_lines`, `truncated_bytes` and the
warnings. A blockwise selection has `columns_known: false` and is returned as
separate `lines` with `contiguous: false`, never as fabricated contiguous
text. When no visual selection is active, `selection.active` and `range_known`
are false and the reason states that historical marks are not used. If the
scope is unavailable, say so; the basic fields are still valid. A missing
parser is never created by the snapshot.

If `get_context` is unavailable (older server), use the guarded read and
active-selection Lua fallback below. The snapshot does not return full
diagnostic items; use the debug/LSP tools for those.

## Workflow

1. **Identify the instance and buffer.** If `get_context` is available, call
   it once for a snapshot; otherwise call `debug_get_environment` for the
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
     "end": 60,
     "expected": { "buffer_id": 3, "changedtick": 12 }
   }
   ```

   `start` is 0-based and inclusive; `end` is 0-based and exclusive; `-1`
   means end of document. The same range applies to buffer IDs, relative
   paths and absolute paths; a valid empty range returns empty text. A
   negative `start`, `end < -1`, reversed or out-of-range range returns a
   parameter error with the range and line count, so callers that relied on
   lenient truncation must clamp using `list_buffers` line counts or handle
   the error. Invalid or unloaded buffers return a clear parameter error.
   Prefer the buffer ID over a path so the read reflects unsaved content
   (`buffer_id: 0` is the current buffer). Only fall back to a path when the
   buffer is not open.
   Pass `expected` when the answer depends on the exact revision you already
   observed. The target checks buffer, path and changedtick in the same call
   and refuses with `context_changed` instead of returning text from a
   different buffer or a newer edit.
4. **Read the selection.** `read` takes line ranges, not editor selection
   marks. Read the *active* selection from the current anchor and cursor, not
   from the historical `'<` and `'>` marks, which may belong to an earlier
   selection or another client:

   ```lua
   local mode = vim.api.nvim_get_mode().mode
   if mode ~= "v" and mode ~= "V" and mode ~= "\22" then
     return {
       active = false,
       range_known = false,
       reason = "no active visual selection; historical '< and '> marks are not used",
     }
   end
   local anchor = vim.fn.getpos("v")
   local cursor = vim.fn.getpos(".")
   local first, last = anchor, cursor
   if first[2] > last[2] or (first[2] == last[2] and first[3] > last[3]) then
     first, last = last, first
   end
   local selection_mode = "charwise"
   if mode == "V" then
     selection_mode = "linewise"
   elseif mode == "\22" then
     selection_mode = "blockwise"
   end
   local start_line = first[2] - 1
   local start_col
   local end_col
   local columns_known = true
   if selection_mode == "linewise" then
     start_col = 0
     end_col = -1
   elseif selection_mode == "blockwise" then
     start_col = nil
     end_col = nil
     columns_known = false
   else
     start_col = first[3] - 1
     local line = vim.fn.getline(last[2])
     local char_index = vim.fn.charidx(line, last[3] - 1)
     if char_index >= 0 then
       end_col = vim.fn.byteidx(line, char_index + 1)
     else
       end_col = last[3] - 1
     end
   end
   local text = nil
   if vim.fn.exists("*getregion") == 1 then
     text = vim.fn.getregion(vim.fn.getpos("v"), vim.fn.getpos("."), { type = mode })
   end
   return {
     active = true,
     selection_mode = selection_mode,
     start_line = start_line,
     start_col = start_col,
     end_line = last[2],
     end_col = end_col,
     columns_known = columns_known,
     text = text,
   }
   ```

   `getpos` returns 1-based line and byte columns. `start_line` and `start_col`
   are zero-based; `end_line` is already the zero-based *exclusive* upper
   bound, so a single selected line 1 gives `start_line = 0` and
   `end_line = 1`. `end_col` is an exclusive byte offset computed on a
   character boundary, so a single `中` gives `end_col = 3`, not `1`.
   For linewise selections the whole lines are covered (`end_col = -1`).
   For blockwise selections `columns_known` is false: `read` cannot express
   block columns, so quote from `text` and report the line range only.
   When no visual selection is active, report the range as unknown instead of
   using stale marks.
5. **Report precisely.** Name the buffer (ID, name, modified state), the exact
   line range, and whether the content is saved or modified. Quote only the
   lines needed for the explanation.

## Present a location without stealing input

`navigate` has two modes. Use the legacy default (`mode: "switch"`) only when
the user asked to switch to the location. When the user asked to show, reveal
or discuss a location while continuing to type, pass `mode: "show"` (also
accepted as `window: "reuse"`); add `center: true` to center the line. `show`
reuses a code window or opens a split without changing input focus, skips
floating windows, terminals, help, Quickfix and modified windows, and returns
`reused_window` or `created_window`, `window_id`, `buffer_id` and
`focus_preserved`. If the server does not advertise `mode`, report the
location as line/column text instead of calling legacy navigation and
stealing focus.

Coordinates are zero-based and columns are UTF-8 byte offsets. Out-of-range
lines, columns past the line end and columns inside a multibyte character are
refused before any visible change. Loading a file can run autocmds; the target
revalidates the expectation and coordinates before committing the display and
keeps unsaved windows untouched.

## Review marks

Review marks are off by default. Enable them only when the user asks: either
add the `--marks` flag to a hook command or pass `review_marks: true` to
`publish_findings` for loaded finding buffers. Use the `review_marks` tool to
inspect them:

- `list` returns actual current positions, so marks stay locatable after later
  edits insert lines; entries carry `kind` (added, changed, deleted or
  review), `batch_id`, `mark_id`, `line`, `character`, `end_line`,
  `end_character`, `severity`, `message` and `attribution`.
- `next`, `prev` and `jump` move the cursor through marks using the
  focus-preserving navigation mode. `jump` needs `mark_id`; `next`/`prev` can
  be filtered with `batch_id` and `buffer`.
- `clear` takes `batch_id` to remove one batch, optionally scoped to one
  `buffer`; use `all: true` only to clear every batch as an explicit cleanup.
  Report how many marks and batches were removed and the remaining count.

Attribution is conservative: hook diffs are marked as agent only when trusted
old/new or patch content verifies against the before/after text; path-only
events are external changes, and conflicts, missing baselines or over-budget
diffs create no misleading marks. Clearly label external marks as external,
never as agent edits. Saving a buffer removes that buffer's modification
marks; a failed save keeps them. Review findings clear only by batch, and
marks never write files or alter buffer text.

## Unsaved content

- `read` with `buffer_id` returns the current buffer text, including unsaved
  changes.
- A modified buffer whose name is empty is a scratch buffer; say so instead of
  treating it as a file.
- Do not save, reload or switch buffers to make a read easier.

## Several instances

When two instances edit a file with the same name, compare the working
directory, pid, buffer name, line count and modified state from
`debug_get_environment` or `inspect_instance`. If only one instance has unsaved
changes and the user asked about those changes, use it and say why. Otherwise
ask; never merge content from two instances.

The same rule applies inside one instance: two buffers can share a file name,
and two windows can show different buffers. Read by the buffer ID plus
`expected` buffer and changedtick rather than by the displayed name.

## After the editor moves

A buffer switch, a reload, or an edit invalidates a selection made earlier.
When a read or navigate returns `context_changed`, re-read the environment
and the buffer, then choose again. Do not retry the same `expected` values;
they describe the state that no longer exists.

## Missing resources

If `nvim-connections://` is unavailable, discover the target with
`list_instances` or `resolve_instance`, connect with `connect` or `connect_tcp`,
then continue with `debug_get_environment` and `read`. Report that the resource
listing was not available.

## Do not start capture from this skill

Context reads are read-only and do not start `debug_session`, call tracing,
breakpoints or any event listener. If the user needs a transient fault or
runtime value captured, hand off to `nvim-debug` (and `nvim-plugin-dev` for an
isolated regression) so consent, scope and cleanup are handled there.

## Limits

- Long files must be read in ranges; do not dump the whole buffer.
- A range is a line range in the buffer, not a byte range in the file.
- Out-of-range reads are refused rather than truncated; do not retry the
  same range expecting partial text.
- Cursor reads return zero-based row and column values; state that convention
  when quoting them.
- The read tools do not evaluate LSP semantics; for diagnostics use
  `nvim-lsp-debug`.
