# Converting a reproduction into portable mini.test

The generated regression test must run in the plugin project without MCP,
the agent or absolute machine paths. Use the templates in `templates/` as
starting points and instantiate them on demand: copy only the files the
project needs, never overwrite an existing user test, and keep examples out of
the project's test discovery (`tests/**/test_*.lua`).

## Mapping MCP steps to child operations

| Reproduction step | mini.test child operation |
| --- | --- |
| open/command | `child.cmd('YourCommand ...')` or `child.cmd('edit ...')` |
| keys | `child.type_keys(...)` with real mapping keys; never call the internal callback directly when a mapping exists |
| query/assert | read `child.api`/`child.lua_get` state (buffer lines, cursor, options, extmarks, window config) and compare values |
| lua state setup | `child.lua(...)` / `child.lua_get(...)` |
| async wait | `vim.wait(timeout, condition, 10)` with a deadline; assert the condition, and include the actual state in the failure message |
| screen/UI | assert window config, border, relative target, bounds, text lines and extmark `hl_group` first; use a reference screenshot only when state cannot express the behavior |

- Use a fresh child per case or restart it in `pre_case`; stop it with
  `child.stop()` in `post_case` so a failed assertion does not leak processes.
- Pass special text as real input (`child.cmd` arguments or typed keys) and
  compare the full original string (quotes, backslashes, Unicode).
- Send mapped keys through the mapping (for example `child.type_keys('gs')`)
  and assert the visible result/callback count; do not call private functions.
- Keep geometry assertions relative to the editor bounds: `relative`,
  `anchor`, `row`, `col`, `width`, `height`, `border` and visibility inside
  `vim.o.columns`/`vim.o.lines`. Do not hard-code machine-specific rows.
- Highlight assertions should compare the semantic highlight group/extmark,
  not only text. A screenshot is appropriate only when highlighting or
  layout cannot be asserted structurally.
- For async behavior, vary the completion delay in tests and always use a
  bounded deadline. For a never-completing operation, assert that the wait
  fails and print the actual state (lines/state observed at the deadline).
- Do not read a version string or feature flag to manufacture a failure. The
  test must fail because the old implementation violates the stated behavior.

## Standalone entry and offline dependencies

`templates/minimal_init.lua` is the standalone headless entry. From the
project root:

```bash
NVIM_PLUGIN_DEPS="/path/to/mini.nvim,/path/to/other" \
  nvim --headless -n -i NONE -u tests/minimal_init.lua \
  -c "lua require('mini.test').run()"
```

- `NVIM_PLUGIN_DEPS` lists local dependency directories to append to
  `runtimepath`; no download or network step is part of the test.
- `NVIM_PLUGIN_ROOT` overrides the project root (defaults to cwd).
- `NVIM_PLUGIN_BOOTSTRAP` is an optional Lua file run after options.
- If the project already has its own test entry (for example Plenary or a
  custom mini.test script), keep it unchanged. Add the new mini.test file
  under `tests/**/test_*.lua` and verify both entries independently.

## Templates

- `templates/minimal_init.lua`: headless init, runtimepath, a child sourceable
  loader and optional mini.test setup.
- `templates/test_plugin.lua`: command/mapping/buffer child helpers, module
  source check and a replaceable `@PROJECT_TEST_BODY@` test body.
- `templates/test_ui.lua`: fixed-size child helpers, `wait_until`,
  `floating_windows` and replaceable UI assertion bodies.

Replace `@PROJECT_TEST_BODY@` before running; an unedited template fails with
an explicit message instead of producing a false green. Avoid overwriting
files: pick a new test file name when a same-named test exists, and preserve
the user's existing assertions.

## Screenshots (only when necessary)

1. Check the approved reference exists before running. A missing reference is
   reported as missing; it never writes a formal baseline.
2. The first capture writes only to a candidate directory and is blocked from
   acceptance until a human/evaluator reviews it.
3. Copy the approved candidate to both version trees. Never refresh an
   existing baseline automatically; a mismatch fails and leaves the original
   file and its hash unchanged while reporting a viewable diff.
