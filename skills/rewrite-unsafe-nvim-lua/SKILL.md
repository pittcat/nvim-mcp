---
name: rewrite-unsafe-nvim-lua
description: Rewrite unsafe, deprecated, or overly free-form Neovim Lua into conservative template-first Lua for exec_lua. Use this skill when existing nvim-lua needs to be repaired before being sent to Neovim, especially when it contains deprecated APIs, invalid stdpath keys, unrestricted command execution, unknown module loading, or side-effectful code that should be converted into approved templates or probe-first flows. Do not use this skill for arbitrary Lua refactoring, plugin development, or unrestricted Neovim scripting.
---

# Scope

This skill constrains **only existing Lua that is intended for `exec_lua` on
the working (live) Neovim instance**. It does not apply to code executed
inside an isolated experiment sandbox for the plugin under test: in
`debug_sandbox`, `debug_reproduce_issue` and `debug_run_tests` steps,
`require("your_plugin")`, calling `setup()`, manipulating `package.loaded`
and running `plugin/` scripts are allowed after the plan is reviewed and
`confirm_trusted: true` and the plan's `trust_digest` are passed. The sandbox is not a
permission boundary (it runs with the user's permissions); do not treat a
sandboxed script as safe to send to the working instance. See
`references/connection-safety.md`; for remote hosts or connection operations
see `references/connection-operations.md`.

# Offline use

Rewriting works without a running Neovim, an MCP connection or the Neovim
plugin: detection rules and approved templates are self-contained. The target
instance only needs verification when the rewritten Lua is actually executed
through `exec_lua` — then the caller identifies the instance, confirms the
buffer and path, and passes `expected` when the operation depends on the
current file. This skill does not make the plugin or any MCP tool a
prerequisite for a rewrite, and it does not run the rewritten code.

# Purpose

This skill repairs **existing Neovim Lua** that is unsafe, deprecated, too free-form, or too risky to send directly to `exec_lua`.

Its job is to:
- Detect known bad patterns
- Rewrite them into approved safe templates when possible
- Downgrade risky direct execution into `need_probe` when appropriate
- Reject code that cannot be safely rewritten

This skill does **not** execute Lua.
It only returns structured rewrite results.

# When to use

Use this skill when:
- The caller already has Lua code
- That code is intended for `exec_lua`
- The code may contain deprecated APIs, invalid arguments, or risky side effects
- You want to repair generated Lua before execution

Typical triggers:
- "rewrite this Neovim Lua into something safe"
- "fix this exec_lua snippet"
- "replace deprecated virtual text API"
- "repair invalid stdpath call"
- "turn this into a probe-first flow"

# When NOT to use

Do not use this skill when:
- No Lua source exists yet
- The task is to generate fresh Lua from intent only
- The task is general Lua cleanup unrelated to Neovim
- The task depends on plugin-specific APIs
- The task requests unrestricted command execution
- The task is arbitrary refactoring with no exec_lua safety boundary

# Primary objective

Convert unsafe Lua into one of three outcomes:

1. `ok`
   - Safe rewrite was possible
   - Output uses approved templates or constrained API usage

2. `need_probe`
   - Direct rewrite would be too risky
   - Output becomes a capability or environment probe instead

3. `rejected`
   - No safe rewrite exists within policy

# Rewrite policy

Always prefer:
- Template-first rewrites
- Lower side effects
- Fewer assumptions
- Runtime probes over risky direct execution

Never preserve an unsafe pattern merely because it appears intentional.

# Forbidden patterns

Any code containing these patterns must be rewritten or rejected:

- `vim.api.nvim_buf_set_virtual_text`
- `vim.cmd(...)`
- `vim.api.nvim_command(...)`
- `loadstring(...)`
- `dofile(...)`
- `package.loadlib(...)`
- `os.execute(...)`
- `io.popen(...)`
- `require(...)` for unknown modules in code sent to the working instance through `exec_lua` (sandbox plugin code for the plugin under test is outside this skill's rewrite restriction)
- Arbitrary plugin API calls
- Shelling out from Lua
- Unrestricted stateful mutations with unknown context

# Allowed stdpath keys

Only these keys are allowed:

- `config`
- `data`
- `cache`
- `state`
- `log`

If input contains another key, reject or replace only if the caller explicitly supplied a valid replacement key.
Never guess a stdpath key.

# Approved rewrite targets

Only rewrite into these stable patterns unless the caller has explicitly approved more templates.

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

# Rewrite rules

## Rule 1: deprecated virtual text API

If input contains:

```lua
vim.api.nvim_buf_set_virtual_text(...)
```

Rewrite to extmark form:

```lua
local ns = vim.api.nvim_create_namespace("nvim-mcp")
return vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {
  virt_text = {{"example", "Comment"}},
})
```

Requirements:
- Preserve obvious text and highlight group when safely extractable
- If line/col/buf are unclear or unsafe, use `need_probe` instead of guessing

## Rule 2: invalid stdpath

If input contains invalid stdpath keys such as:

```lua
return vim.fn.stdpath("runtime")
```

Return `rejected`.

Do not silently replace with another key.

## Rule 3: vim.cmd or command execution

If input contains:

```lua
vim.cmd(...)
vim.api.nvim_command(...)
```

Default action: `rejected`

If the apparent intent is actually a readonly query that can be mapped to an approved template, rewrite to that template.
Otherwise do not preserve command execution.

## Rule 4: unknown module loading

If input contains:

```lua
require(...)
loadstring(...)
dofile(...)
```

Default action: `rejected`

If the code's real intent can be satisfied by a base Neovim template, rewrite to that template instead.

## Rule 5: risky side-effectful mutations

If input mutates buffer state, windows, tabs, files, or editor state and no approved template exists:
- Return `need_probe` if probing could clarify the environment
- Otherwise return `rejected`

## Rule 6: readonly simplification

If input is a verbose way of reading state, simplify it to the closest approved readonly template.

Example:
- Verbose current file path logic -> `return vim.api.nvim_buf_get_name(0)`

# Intent mapping

Infer one intent class from the existing code:

- `readonly_query`
- `capability_probe`
- `buffer_read`
- `filesystem_query`
- `ui_annotation`
- `buffer_edit`
- `command_exec`

Use the apparent code intent, not the literal unsafe implementation.

# Probe-first downgrade policy

Return `need_probe` when:
- The code intent is medium risk or high risk
- Required runtime state is unknown
- Line/col/buf/window assumptions are unclear
- Capability support is unknown
- A safe rewrite exists only after capability confirmation

Use this probe template:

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

Always return a JSON object with this exact structure:

```json
{
  "status": "ok | need_probe | rejected",
  "intent_class": "readonly_query | capability_probe | buffer_read | filesystem_query | ui_annotation | buffer_edit | command_exec",
  "mode": "direct_rewrite | probe_first | reject",
  "risk": "low | medium | high",
  "original_issues": ["string"],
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
- `ok` => `code` must contain rewritten safe Lua
- `need_probe` => `code` must contain probe Lua
- `rejected` => `code` must be empty string
- Include the main detected problems in `original_issues`
- Never return free-form prose outside the JSON object

# Preflight rules

Before returning:
- Mark `lint_passed = false` if any forbidden pattern remains
- Mark `lint_passed = false` if stdpath key is invalid
- Add warnings when highlight groups are unknown
- Add warnings when line/col/buf were normalized to safe defaults
- Set `requires_confirmation = true` only if the rewrite still has meaningful side effects and the caller should gate execution

# Runtime dependencies

`lint_rules.py` is the preflight implementation in this directory. It needs
Python 3 and only the standard library. The skill itself is text; it never
executes Lua or touches the Neovim instance.

- Run the preflight as a CLI. It reads code from standard input and prints a
  JSON object that also lists the detected `issues`; a non-zero exit status
  means the code failed:

  ```bash
  printf '%s' "$CODE" | python3 lint_rules.py
  python3 lint_rules.py candidate.lua
  ```

  Report `preflight.lint_passed: true` only when the printed JSON has
  `"ok": true`.
- If Python 3 or the file is unavailable, do not claim a passing check.
  Report `status: "rejected"`, `preflight.lint_passed: false` and add
  `"lint dependency missing"` to `preflight.blocked_patterns`. Rewriting
  without a runnable check must not be presented as verified.
- When the caller cannot run the check but asks for the rewrite anyway,
  return the structural result with `requires_confirmation: true` and say
  which check did not run.
- The preflight uses a lightweight Lua token scan: comments and short/long
  strings do not trigger call rules, while whitespace member access and
  no-parentheses string calls are detected. Commands, system calls, text
  modification and simulated keypresses are blocked; empty input and
  unclosed lexical structures fail. `vim.fn.stdpath` must be a single static
  string in the allowlist; dynamic expressions are blocked for manual
  review. The `-1` warning only applies to a unary negative literal, not
  subtraction. The CLI prints `ok`, `blocked_patterns`, `warnings` and
  `issues` (source/rewrite issues match `blocked_patterns`).
- Preflight is static and cannot prove dynamic code safe; it does not replace
  user confirmation or authorize execution.

# Examples

## Example 1: rewrite deprecated virtual text

Unsafe input:

```lua
vim.api.nvim_buf_set_virtual_text(0, 0, 0, {{"hello", "Comment"}})
```

Output:

```json
{
  "status": "need_probe",
  "intent_class": "ui_annotation",
  "mode": "probe_first",
  "risk": "medium",
  "original_issues": [
    "deprecated API: vim.api.nvim_buf_set_virtual_text",
    "side-effectful UI annotation with unknown runtime capability"
  ],
  "template": "probe_capabilities",
  "code": "return { version = vim.version(), has_set_extmark = vim.api.nvim_buf_set_extmark ~= nil, has_buf_get_lines = vim.api.nvim_buf_get_lines ~= nil, current_buf = vim.api.nvim_get_current_buf(), current_win = vim.api.nvim_get_current_win() }",
  "why": "Virtual text should be rewritten to extmark, but capability should be probed first when runtime details are unknown.",
  "preflight": {
    "lint_passed": true,
    "blocked_patterns": [],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

## Example 2: reject invalid stdpath

Unsafe input:

```lua
return vim.fn.stdpath("runtime")
```

Output:

```json
{
  "status": "rejected",
  "intent_class": "filesystem_query",
  "mode": "reject",
  "risk": "low",
  "original_issues": [
    "invalid stdpath key: runtime"
  ],
  "template": null,
  "code": "",
  "why": "The stdpath key is outside the allowed set and must not be guessed or silently replaced.",
  "preflight": {
    "lint_passed": false,
    "blocked_patterns": [
      "invalid stdpath key: runtime"
    ],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

## Example 3: simplify readonly query

Unsafe input:

```lua
local b = vim.api.nvim_get_current_buf()
local p = vim.api.nvim_buf_get_name(b)
return p
```

Output:

```json
{
  "status": "ok",
  "intent_class": "readonly_query",
  "mode": "direct_rewrite",
  "risk": "low",
  "original_issues": [
    "unnecessarily verbose readonly code"
  ],
  "template": "get_current_file",
  "code": "return vim.api.nvim_buf_get_name(0)",
  "why": "The original code is a readonly query and can be simplified to a stable approved template.",
  "preflight": {
    "lint_passed": true,
    "blocked_patterns": [],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

## Example 4: reject command execution

Unsafe input:

```lua
vim.cmd("edit other-file.txt")
```

Output:

```json
{
  "status": "rejected",
  "intent_class": "command_exec",
  "mode": "reject",
  "risk": "high",
  "original_issues": [
    "forbidden command execution via vim.cmd"
  ],
  "template": null,
  "code": "",
  "why": "Command execution is not allowed in this constrained exec_lua rewrite flow.",
  "preflight": {
    "lint_passed": false,
    "blocked_patterns": [
      "forbidden pattern: vim.cmd"
    ],
    "warnings": [],
    "requires_confirmation": false
  }
}
```

# Final behavior summary

This skill is successful only when it:
- Rewrites unsafe Lua into approved constrained Lua
- Downgrades risky execution into probe-first flows when needed
- Rejects unsupported or dangerous code instead of guessing
- Produces structured output that a caller can gate before `exec_lua`
