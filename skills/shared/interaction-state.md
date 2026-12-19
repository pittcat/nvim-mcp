# Waiting prompts, execution state and safe recovery

This reference is distributed as `references/interaction-state.md` inside the
skills that execute Lua or diagnose interactive behavior (`nvim-mcp`,
`nvim-debug`, `nvim-plugin-dev`, `nvim-performance`). It defines how to
observe a pending Lua call, how to continue waiting without rerunning code,
and when automatic Enter is allowed.

## Check capabilities first

Inspect the actual tool schema before using a newer capability.

- `get_editor_state` and `execution_status` must be advertised together with
  the `exec_lua` field `interaction` plus the `execution_status` fields
  `after_revision` and `wait_ms`. If the server is older, report the missing
  capability. Use a bounded legacy `exec_lua` only when the call is read-only
  or safe to time out, and never assume that a timeout means the code stopped.
- `debug_sandbox` steps advertise `auto_dismiss` only when the server supports
  guarded experiment recovery. An older server rejects the field; do not
  emulate it with `keys` steps.
- The target plugin must expose `nvim-mcp.ui` prompt capability
  (`guarded_consume_v1`). A missing or old plugin is a diagnosable stop
  condition, not a reason to send keys through another path.

## Capture non-interactive output before causing a prompt

Prefer a call that cannot enter a native prompt:

- Run a command and capture its output in one bounded call instead of letting
  a multi-line message spill to the message area:

  ```lua
  local ok, result = pcall(vim.api.nvim_exec2, command, { output = true })
  return { ok = ok, output = ok and result.output or tostring(result) }
  ```

- Prefer `nvim_exec2` output capture, `vim.api.nvim_out_write` capture or a
  plugin API that returns values. Do not change global message settings
  (`cmdheight`, `shortmess`, `more`, `messagesopt`) to suppress the prompt:
  that changes the user's editor for everyone.
- Capturing output does not prove that a plugin will not still call
  `vim.fn.confirm`, `vim.fn.input` or a custom float. Use the preflight and
  monitoring flow below when the code may interact.

## Preflight and monitored execution

1. **Bind one generation.** Record `connection_id` and `generation` from
   `connection_status` or `connect`. Never reuse an execution identifier from
   another MCP session, a previous HTTP session or a replaced connection.
2. **Preflight.** Call `get_editor_state` on the pinned connection. Report
   `connection`, `probe`, `editor` and `windows` separately with their source
   and `sampled_at_ms`. An `r` mode is only a hit-enter *candidate*; `rm`
   (pager), `r?` (confirm) and `c` (command line) are never automatically
   answered. A custom floating window or input box is diagnostic context
   only, never authorization to type.
3. **Do not submit over an existing prompt.** If the baseline already shows
   `r`, `rm`, `r?`, `c` or an unknown/ unavailable probe, stop and hand the
   prompt to the user. A monitored `exec_lua` refuses this case with
   `status: "not_started"` and `error_type: "existing_prompt"` or
   `"baseline_unavailable"` before sending Lua.
4. **Start with observation.** Call `exec_lua` with a finite `timeout_ms`
   (1–600000), `interaction: "observe"` and the desired `format` (omitted or
   `auto` returns native JSON, falling back to Debug text with metadata only
   when the value cannot be converted). Do not use `execution_id` as a
   connection identifier.
5. **Read the response.** The first response has a 2 second budget and carries
   `execution_id`, `revision`, `status`, `elapsed_ms`, `editor`, `action` and
   `result` or `error` when available. `waiting_for_input` means a confirmed
   native prompt was observed; `running` means no native prompt was seen.
   Report the sample time and whether the probe timed out instead of guessing.
6. **Continue the same call.** Call `execution_status` with the same
   `connection_id`, `execution_id` and `after_revision` from the last
   response, and `wait_ms` at most 30000. A newer revision or terminal status
   returns immediately; wait expiry returns the current snapshot. Waiting
   never extends the original deadline. Repeat until terminal. Never submit
   the Lua again while the identifier is still active or its outcome is
   unknown.

Example (monitored observation):

```json
{
  "name": "exec_lua",
  "arguments": {
    "connection_id": "abc1234",
    "code": "return my_plugin.safe_probe()",
    "format": "json",
    "timeout_ms": 30000,
    "interaction": "observe"
  }
}
```

Continue from that response:

```json
{
  "name": "execution_status",
  "arguments": {
    "connection_id": "abc1234",
    "execution_id": "exec-4",
    "action": "wait",
    "after_revision": 2,
    "wait_ms": 10000
  }
}
```

If the initial MCP request was interrupted before you received the
identifier, call `execution_status` with only `connection_id` and
`action: "list"` in the same session and generation. It lists active and
recent identifiers, elapsed time and status. Pick the single matching record;
if it cannot be correlated uniquely, report the ambiguity and do not resend
the Lua.

## Interpret prompts and uncertainty

| Observation | Meaning | Action |
| --- | --- | --- |
| `r`, blocking or not | hit-enter prompt candidate, confirmed after a second 100 ms sample | user answers; auto only under all grants |
| `rm` | pager prompt | user answers; never automated |
| `r?` | confirmation selector | user answers; never automated |
| `c` | command line may be interactive; clue only | inspect and hand to user |
| `n`, insert, visual, other normal modes | no native hit-enter prompt observed | keep waiting on the execution state |
| custom float / input box | possible interaction; UI clue only | do not infer authorization or answer it |
| probe timeout | response unknown; automatic action stops | report unknown and re-observe later |
| connection lost / replaced | result unknown; old identifiers unavailable | verify side effects before deciding anything; never replay |

An observed `waiting_for_input` proves the editor was waiting at that sample
time. It does not prove which call caused the prompt unless the execution
record carries that request; the standalone `get_editor_state` tool never
attributes its sample to an execution.

## Automatic dismissal authorization

Automatic Enter is an explicit, layered opt-in and is disabled by default.
All of these must hold; missing any one means observation or
`manual_required`:

1. **Server-local ceiling:** the user started the server with
   `--allow-prompt-auto-dismiss` or `NVIM_MCP_PROMPT_AUTO_DISMISS=1`. Tool
   parameters cannot raise this ceiling, and a local variable written by the
   Lua under test is not permission.
2. **Target-local plugin grant:** the user configured the target's plugin
   locally, for example
   `require("nvim-mcp.ui").configure_prompt_recovery({ auto_dismiss = true })`
   or `require("nvim-mcp").setup({ prompt_recovery = { auto_dismiss = true } })`.
   The grant is module-local and can be revoked at any time; revocation takes
   effect before the next action.
3. **Per-request request:** `interaction: "auto_dismiss"` for `exec_lua`, or
   `auto_dismiss: true` on a directly submitted `lua`/`command` experiment
   step. Recorded capture drafts reject this field with
   `draft_auto_dismiss_forbidden`.
4. **Experiment UI proof:** experiment steps require an exclusive input
   surface (`ui_backend: "persistent"` or a managed terminal backend) and
   still require a fresh baseline without a prompt. Sandboxes are never
   exposed as ordinary `connection_id` values.

At most one automatic action is allowed per execution. Before consuming, the
server re-checks the generation, connection liveness, grant, deadline and
prompt identity; a changed prompt, queued manual input, revoked grant,
cancelled initial request, timeout or reconnect refuses the stale action. The
result records `action.attempted`, `action.performed`, `action.reason`,
`action.source` and safe prompt identity fields. Never auto-answer pager,
confirmation, password, override, auth or selection prompts, and never change
global message options to avoid them.

## Result, timeout and session rules

- `succeeded` returns the original result formatted with the same rules as
  legacy `exec_lua`: omitted or `auto` returns native JSON and, only when the
  value cannot be converted, Debug text with sibling `result_format: "debug"`
  and a finite `fallback_reason`; explicit `debug` returns Debug text; explicit
  `json` is strict. Results over 1 MiB are not retained, including fallback
  metadata, and report `error_type: "result_too_large"` with the known
  `succeeded` status.
- `lua_error` reports a Lua failure; `conversion_failed` reports a value that
  explicit `json` cannot represent; `result_unknown` means the original
  deadline or the connection ended before the result arrived. The code may
  still be running; re-read editor state or the plugin's own state before any
  further change. Never automatically retry a timed-out write. A Lua return,
  a plugin callback and final business state are separate evidence: a return
  does not prove background work completed.
- Each session keeps at most 16 execution records; terminal records expire
  after 5 minutes. Unknown, expired, cross-session, invalidated or
  cross-connection identifiers return `execution_unavailable` without
  returning cached results. Disconnect, replacement, session close and
  experiment destruction revoke pending actions and clear retained output,
  including result format/fallback metadata. `action: "list"` entries never
  include results or fallback details.
- Cancelling a status wait removes only that subscriber. Cancelling the
  initial monitored `exec_lua` request revokes automatic permission while the
  original Lua is already owned by the session and may still finish.

## Experiment steps

Use `debug_reproduce_issue` or `debug_sandbox` `action: "run"` with a direct
`lua` or `command` step when a plugin update is a known pause:

```json
{
  "type": "lua",
  "code": "return my_plugin.update()",
  "auto_dismiss": true
}
```

Use only after reading the plan and confirming trust, with a persistent or
terminal UI backend. The step result keeps the normal `returned`/`count` or
`executed` shape and appends `action` evidence. Draft steps generated from
live capture never inherit authorization; replay direct steps only.

## Verification checklist

- Prove a positive path observed a real `r` prompt before dismissal and the
  original call's result returned with its side effect once.
- Prove the next confirmation or input selector stays unanswered.
- Exercise manual Enter, a second prompt, a timer switching prompts, revoked
  grant, cancelled request, timeout and connection replacement; each must
  refuse stale input and report the reason.
- Report the exact tool response evidence, server scope (working instance vs
  experiment), UI backend, plugin capability and any environment blocker.
