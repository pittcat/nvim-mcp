# UI-driven verification in an experiment

This reference covers the persistent UI surface for plugin behavior that is
defined by visible output: floating windows, highlights, layout, focus and
screen text.

## Setup

- Create the experiment with `debug_sandbox` `mode: "custom"`,
  `ui_backend: "persistent"` and explicit `cols`/`rows` when the plugin
  reacts to size or popup placement. Keep the default temporary UI for plain
  state/buffer assertions.
- Never attach a UI to the working instance for verification. Do not send
  exploratory input to the user's editor.
- After creating the experiment, read the first `screen` frame before
  judging layout; the first complete frame is the baseline.

## Steps and waiting

The steps are available in `debug_reproduce_issue` and `debug_sandbox`
`action: "run"`:

- `keys`: `mode` is `input` (`nvim_input`), `normal` (`normal!`) or `insert`
  (literal text). Invalid key names fail the step without typing them.
- `lua`, `command`, `trigger`, `query`, `assert`: drive state and read probes.
- `screen`: capture the main text grid (or a persistent frame). Floating
  windows are separate grids; use the `floats` probe for their geometry.
- `screen_wait`: wait for a complete frame satisfying a condition:
  `text_present` (`text`), `text_absent` (`text`), `next_refresh`, `changed`
  (`since`/`base` frame id) or `idle` (`idle_ms`). Always set a bounded
  `timeout_ms`. Wait for the target content/state change; do not replace this
  with a fixed sleep or a count of refreshes.
- `screen_diff`: compare `base` and `target` frames (text, size, cursor,
  mode). Use it to find remnants after close and before/after differences.
- `screen_assert`: compose assertions on a frame and current-page floating
  windows (`floats`), including `float_path`, `float_visible`, `window`,
  `relative`, `anchor`, `row`, `col`, `width`, `height`, `border`,
  `condition`/`text`, `path`/`op`/`value` and optional `query`. A failed
  assertion reports expected and actual and stops later steps.
- `resize`: resize the persistent UI explicitly when testing layout bounds.
- Probes: `window` (config, geometry, buffer lines), `complete`, `extmarks`
  (including `hl_group`, `virt_text` fields), `statusline`, `floats` (all
  floats with border offsets, occlusion and visibility) and `screen`.

## Evidence rules

1. A stale frame from before an input is not proof the input took effect.
   Start a wait before sending input or use a named baseline `since` frame;
   require a newer frame plus the expected content/state.
2. Record the frame ID, size, focused window, overlay/float geometry and the
   query result as evidence. A capture failure is reported as a failure, never
   invented or replaced by a guess.
3. When a behavior is defined by a callback or count (for example duplicate
   submission, buffer/autocmd leaks), assert both the visible result and the
   count. A normal screen with a doubled callback is still a defect.
4. Compare closed-state observations against the pre-open baseline: leftover
   rows, floating windows, extmarks, buffers, mappings and autocmds are
   findings even when the open-state screen looked correct.
5. If resize or redrawing makes a frame stale, take a new baseline frame
   instead of asserting against the old one.


## Floating windows, completion signals and async callbacks

- Assert floating windows by their own probe/state (`floats` geometry,
  `screen_assert` float fields or an isolated Lua read of window config and
  buffer filetype) rather than inferring them from main-grid text.
- Wait for the plugin's real completion signal (including a per-round counter)
  with a bounded deadline, then take the independent float/state observation.
  A fixed sleep or wait timeout is not evidence that a close completed.
- After closing a floating window, exercise any deferred callback and assert
  it does not touch an invalid window/buffer or raise an asynchronous error.
  A guarded callback in the fixed version must produce no errors; record the
  completion signal and error count in the test evidence.
