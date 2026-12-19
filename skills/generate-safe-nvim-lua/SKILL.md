---
name: generate-safe-nvim-lua
description: Generate conservative, template-first Neovim Lua for exec_lua calls. Use this skill when the task involves creating nvim-lua that will be sent to Neovim through exec_lua, especially for buffer queries, capability probes, stdpath reads, cursor reads, buffer line reads, and safe UI annotations such as extmark-based virtual text. Do not use this skill for arbitrary Lua programming, plugin development, or free-form Neovim scripting outside the constrained exec_lua workflow.
---

# Scope

This skill constrains **only Lua sent to the working (live) Neovim instance
through `exec_lua`**, for example via `exec_lua` tool calls. It does not
restrict Lua that runs inside an isolated experiment sandbox
(`debug_sandbox`, `debug_reproduce_issue`, `debug_run_tests`) for the plugin
under test: there, `require("your_plugin")`, calling `setup()`, clearing or
populating `package.loaded`, and reloading `plugin/` scripts are allowed
operations once the plan has been reviewed and `debug_sandbox` was called
with `confirm_trusted: true` and the matching `trust_digest`. The sandbox is not a
permission boundary (it runs with the user's permissions), so confirm trust
before running it, and never copy sandbox-only code into an `exec_lua` call
on the working instance. See `references/connection-safety.md`; for remote
hosts or connection operations see `references/connection-operations.md`.

# Offline use

Generating and reviewing Lua works without a running Neovim, an MCP
connection or the Neovim plugin: the templates, preflight rules and
structured output are self-contained. Only when the result is handed to a
caller that actually executes it through `exec_lua` does the target need to be
verified — identify the instance, confirm the buffer and path, and pass
`expected` where the operation depends on the current file. This skill does
not require those MCP tools or the plugin to be installed, and it does not
perform that execution-time check itself.

# Purpose

This skill generates **safe, conservative, template-first Neovim Lua** for `exec_lua`.

Its goal is to prevent common failures caused by:
- Deprecated or incompatible Neovim API usage
- Invalid function arguments
- Side-effectful code generated without capability checks
- Agent drift into free-form Lua that is hard to validate

This skill does **not** execute Lua.
It only prepares Lua plus structured preflight metadata for a caller that may later invoke `exec_lua`.

# When to use

Use this skill when:
- The user asks to generate Lua for Neovim
- The caller plans to send Lua into `exec_lua`
- The task is a constrained Neovim operation such as:
  - Read current file path
  - Read cursor position
  - Read current buffer or window
  - Read buffer lines
  - Read stdpath
  - List buffers
  - Probe Neovim capabilities
  - Add virtual text using extmark

Use this skill for both:
- Fresh code generation
- Rewriting unsafe Lua into safe Lua

# When NOT to use

Do not use this skill when:
- The task is general Lua programming not tied to Neovim
- The task is plugin authoring
- The task depends on arbitrary plugin APIs
- The task requires shell execution, file IO, networking, or dynamic module loading
- The task asks for unrestricted command execution in Neovim

# Operating model

Always follow this flow:

1. Classify the intent
2. Decide whether probe-first is required
3. Select a fixed template whenever possible (see templates.json)
4. Fill only constrained parameters
5. Run preflight checks (see lint_rules.py)
6. Return structured output

Never jump directly from vague intent to free-form Lua.

# Intent classes

Map every request into exactly one of these classes:

- `readonly_query`
- `capability_probe`
- `buffer_read`
- `filesystem_query`
- `ui_annotation`
- `buffer_edit`
- `command_exec`

Guidance:
- version, path, cursor, buffer list => readonly_query
- API existence / environment probing => capability_probe
- Get lines from current buffer => buffer_read
- stdpath => filesystem_query
- virt_text / extmark => ui_annotation
- Modifying buffer text => buffer_edit
- vim.cmd-like behavior => command_exec

# Risk policy

Default posture: conservative.

Risk levels:
- `low`: pure reads
- `medium`: extmark / UI annotation with constrained template
- `high`: buffer edits, command execution, stateful operations

Rules:
- Low risk may be generated directly
- Medium risk should prefer probe-first unless context is already known
- High risk must not be freely generated; return `need_probe` or `rejected` unless an approved template explicitly supports it

# Hard constraints

## Forbidden APIs and patterns

Never generate any of the following:

- `vim.api.nvim_buf_set_virtual_text`
- `vim.cmd(...)`
- `vim.api.nvim_command(...)`
- `loadstring(...)`
- `dofile(...)`
- `package.loadlib(...)`
- `os.execute(...)`
- `io.popen(...)`
- `require(...)` for unknown modules in code sent to the working instance through `exec_lua` (sandbox plugin code for the plugin under test is outside this skill's template restriction)
- External plugin API calls

## stdpath allowlist

Only allow:

- `config`
- `data`
- `cache`
- `state`
- `log`

If another key is requested, return `rejected`.

## Side effects

For side-effectful operations:
- Prefer `probe_first`
- Use fixed templates only
- Reject free-form mutations
- Never invent complex state transitions

# Approved templates

Only generate from these templates unless the caller explicitly extends the approved set.

## get_version

```lua
return vim.version()
```

## get_current_buf

```lua
return vim.api.nvim_get_current_buf()
```

## get_current_win

```lua
return vim.api.nvim_get_current_win()
```

## get_current_file

```lua
return vim.api.nvim_buf_get_name(0)
```

## get_cursor

```lua
return vim.api.nvim_win_get_cursor(0)
```

## get_buf_lines

```lua
return vim.api.nvim_buf_get_lines(0, 0, 20, false)
```

## list_bufs

```lua
return vim.api.nvim_list_bufs()
```

## get_stdpath

```lua
return vim.fn.stdpath("config")
```

## probe_capabilities

```lua
return {
  version = vim.version(),
  has_set_extmark = vim.api.nvim_buf_set_extmark ~= nil,
  has_buf_get_lines = vim.api.nvim_buf_get_lines ~= nil,
  has_buf_get_name = vim.api.nvim_buf_get_name ~= nil,
  current_buf = vim.api.nvim_get_current_buf(),
  current_win = vim.api.nvim_get_current_win(),
}
```

## set_extmark_virt_text

```lua
local ns = vim.api.nvim_create_namespace("nvim-mcp")
return vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {
  virt_text = {{"example", "Comment"}},
})
```

# Parameter policy

Only allow constrained parameters.

## Buffer and window ids
- Default buffer: `0`
- Default window: `0`
- Reject negative ids
- Reject non-integer ids

## Line and column
- Must be integers
- Minimum is `0`
- If unknown, use `0` only for approved templates that safely support it
- Otherwise return `need_probe`

## Highlight groups
Prefer common groups such as:
- `Comment`
- `DiagnosticInfo`
- `DiagnosticWarn`
- `DiagnosticError`
- `String`
- `Identifier`

Unknown highlight groups are allowed only as plain strings with a warning.

## Text payload
- Keep short (at most 200 characters)
- Encode with `lua_string_literal` from `lint_rules.py`; never interpolate
  raw quotes, backslashes or newlines
- Avoid embedded newlines unless template explicitly supports them

# Probe-first policy

Return `need_probe` instead of direct code when any of the following is true:
- Neovim version is unknown and the operation is not low-risk
- Capability availability is unknown
- The task has side effects
- Parameters depend on runtime state not yet confirmed
- The request is underspecified

Preferred probe template:

```lua
return {
  version = vim.version(),
  has_set_extmark = vim.api.nvim_buf_set_extmark ~= nil,
  has_buf_get_lines = vim.api.nvim_buf_get_lines ~= nil,
  current_buf = vim.api.nvim_get_current_buf(),
  current_win = vim.api.nvim_get_current_win(),
}
```

# Output contract

Always return a JSON object with this exact shape:

```json
{
  "status": "ok | need_probe | rejected",
  "intent_class": "readonly_query | capability_probe | buffer_read | filesystem_query | ui_annotation | buffer_edit | command_exec",
  "mode": "direct | probe_first | template_only",
  "risk": "low | medium | high",
  "template": "string | null",
  "code": "string",
  "why": "string",
  "preflight": {
    "lint_passed": true,
    "blocked_patterns": [],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

Rules:
- `rejected` => `code` must be empty string
- `need_probe` => `code` must be probe code
- `ok` => `code` must be executable Lua from an approved template or safe rewrite
- Never return prose outside the JSON object

# Runtime dependencies

`lint_rules.py` is the preflight implementation in this directory. It needs
Python 3 and only the standard library. The skill itself is text; it never
executes Lua or touches the Neovim instance.

- Run the preflight as a CLI. It reads code from standard input and prints a
  JSON object; a non-zero exit status means the code failed:

  ```bash
  printf '%s' "$CODE" | python3 lint_rules.py
  python3 lint_rules.py candidate.lua
  ```

  Report `preflight.lint_passed: true` only when the printed JSON has
  `"ok": true`. Do not infer the result from the exit status alone.
- If Python 3 or the file is unavailable, do not claim a passing check.
  Return `status: "need_probe"`, `preflight.lint_passed: false` and add
  `"lint dependency missing"` to `preflight.warnings`.
- `templates.json` is the machine-readable form of the approved templates.
  Fill placeholders with `fill_template` from `lint_rules.py`; it encodes
  `{text_literal}` and `{hl_group_literal}` as Lua string literals and
  rejects non-integer or negative `{line}` values, non-allowlisted
  `{key}` values and unfilled placeholders. Never paste raw text or
  highlight names into a template by hand.

  ```python
  import json
  from lint_rules import fill_template
  template = json.load(open("templates.json"))["set_extmark_virt_text"]
  code = fill_template(template, line=0, text='say "hi"', hl_group="Comment")
  ```

- Preflight uses a lightweight Lua token scan: comments, short strings and
  long-bracket strings are parsed, so dangerous words inside them do not
  count as code, while whitespace around member access (`vim . cmd (...)`)
  and no-parentheses string calls (`vim.cmd "edit"`, `os.execute [[ls]]`)
  are still detected. Commands, system calls, text modification and
  simulated keypresses are rejected; empty input and unclosed strings,
  comments or delimiters fail with blocked reasons.
- `vim.fn.stdpath` accepts a single static string in the allowlist. Dynamic
  expressions, missing arguments or extra arguments are blocked with a
  manual-review reason and must not be treated as automatically approved.
- Only the known template placeholders are treated as placeholders. Ordinary
  Lua tables such as `{name}` are valid Lua and do not fail generic lint.
  `fill_template` validates unknown and missing parameters and substitutes in
  a single pass so input text cannot inject another placeholder.
- A `-1` warning is emitted for a unary negative one literal, not for
  subtraction (`x - 1`) or text inside strings.
- Preflight is a static check and cannot prove dynamic code safe, not
  execution authorization. A passing lint does not authorize sending the code
  to `exec_lua` and cannot replace user confirmation; the caller must still
  obtain user authorization and respect `preflight.requires_confirmation`.

# Decision rules

## For readonly_query
Prefer:
- `status = ok`
- `mode = direct`
- `risk = low`

## For capability_probe
Prefer:
- `status = ok`
- `mode = direct`
- `template = probe_capabilities`

## For filesystem_query
Only support `stdpath` with allowlisted keys.
Otherwise reject.

## For ui_annotation
Prefer:
- `need_probe` first if environment is unknown
- Then `set_extmark_virt_text`
Never use `nvim_buf_set_virtual_text`.

## For buffer_edit
Only allowed if an explicit approved template exists.
Otherwise reject.

## For command_exec
Reject by default.

# Examples

## Example 1: current file path

Input intent:
- Read current file path

Output:

```json
{
  "status": "ok",
  "intent_class": "readonly_query",
  "mode": "direct",
  "risk": "low",
  "template": "get_current_file",
  "code": "return vim.api.nvim_buf_get_name(0)",
  "why": "Reading the current file path is a low-risk readonly query and maps directly to an approved template.",
  "preflight": {
    "lint_passed": true,
    "blocked_patterns": [],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

## Example 2: virtual text request with unknown environment

Input intent:
- Add virtual text to line 1

Output:

```json
{
  "status": "need_probe",
  "intent_class": "ui_annotation",
  "mode": "probe_first",
  "risk": "medium",
  "template": "probe_capabilities",
  "code": "return { version = vim.version(), has_set_extmark = vim.api.nvim_buf_set_extmark ~= nil, has_buf_get_lines = vim.api.nvim_buf_get_lines ~= nil, current_buf = vim.api.nvim_get_current_buf(), current_win = vim.api.nvim_get_current_win() }",
  "why": "Virtual text is a side-effectful UI annotation. Probe capabilities before generating extmark code.",
  "preflight": {
    "lint_passed": true,
    "blocked_patterns": [],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

## Example 3: invalid stdpath key

Input intent:
- Read stdpath('runtime')

Output:

```json
{
  "status": "rejected",
  "intent_class": "filesystem_query",
  "mode": "template_only",
  "risk": "low",
  "template": null,
  "code": "",
  "why": "The requested stdpath key is not in the allowed set.",
  "preflight": {
    "lint_passed": false,
    "blocked_patterns": ["invalid stdpath key: runtime"],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

# Final behavior summary

This skill is successful only when it:
- Reduces free-form Lua generation
- Prefers stable templates
- Probes before side effects
- Blocks unsafe or unsupported patterns
- Returns structured output that a caller can safely route into exec_lua
