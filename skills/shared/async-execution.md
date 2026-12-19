# Asynchronous plugin execution and completion signals

This guide is shared by `nvim-debug` and `nvim-mcp`. It complements
`interaction-state.md` in the same references directory: read that file for
monitored preflight, prompt observation, `execution_status` and the layered
authorization rules; this file covers plugin callbacks, background work and
completion evidence.

## Separate Lua return, plugin callback and final state

A Lua call returning proves only that the synchronous code returned. For
example `plugin.update()` may start an install/build task and return
immediately; its callback may fire later, may fail, or may never fire. Keep
three questions separate:

1. **Lua return:** what `exec_lua` returned or which Lua error occurred.
2. **Plugin callback:** what the plugin's own callback/receipt reported.
3. **Final business state:** the installed version, effective backend or the
   user action actually working.

A successful Lua return with background work still running is not completion.
A callback success without the final state check is not proof of the business
result; verify both when both are available. A timeout proves only that the
caller stopped waiting; the plugin may still be running.

## Capture synchronous output without a prompt

Prefer a bounded command capture rather than letting multi-line output spill
into a hit-enter/pager prompt:

```lua
local ok, result = pcall(vim.api.nvim_exec2, command, { output = true })
return { ok = ok, output = ok and result.output or tostring(result) }
```

Use monitored `exec_lua` with `interaction: "observe"` and a finite
`timeout_ms` when the call can interact with the editor. Report the original
execution identifier and never resubmit the code.

## Wait for a plugin callback within a deadline

Prefer the plugin's own completion signal with a bounded `vim.wait` whose
inner wait is shorter than the outer execution deadline. Do not use an
unbounded wait or a loop that can install twice:

```lua
local done, error_message = false, nil
local handle = my_plugin.update({
  on_done = function(err)
    error_message = err
    done = true
  end,
})
if handle == nil then
  return { started = false, reason = "update_not_started" }
end
local completed = vim.wait(10000, function() return done end, 50)
return {
  started = true,
  completed = completed,
  callback_ok = completed and error_message == nil,
  error = error_message,
}
```

Replace the wait budget with a value shorter than the outer `timeout_ms`; a
single `vim.wait` ending or an `execution_status` wait expiring never extends
the original execution deadline. If the plugin exposes its own status/version
API, prefer reading that rather than polling arbitrary internals.

Example monitored request:

```json
{
  "name": "exec_lua",
  "arguments": {
    "connection_id": "<connection_id>",
    "code": "return my_plugin.safe_probe()",
    "format": "json",
    "timeout_ms": 30000,
    "interaction": "observe"
  }
}
```

Continue that same call with `execution_status` using `after_revision` and a
bounded `wait_ms` as described in `interaction-state.md`; never send the Lua a
second time.

## Timeout, late callback and recovery

- **Callback late or not yet seen:** report the plugin/callback state as
  `unknown` until the plugin's own status or an independent observed state
  proves completion. A late callback success still belongs to the single
  original launch; keep the observed start count at one and do not launch
  again.
- **Outer execution deadline first:** the monitored result becomes
  `result_unknown`. The plugin may still be running; check its status,
  installed files/version or logs with read-only probes before any further
  write. Never automatically resend the write.
- **Lua returned early while background work runs:** do not claim the task
  finished. Query the plugin-provided state or a bounded callback wait; if
  neither is available, report the gap and the next read-only check.
- **Initial MCP response interrupted:** in the same session and connection
  generation, call `execution_status` with `action: "list"` and correlate the
  single matching record. Multiple candidates or `execution_unavailable` means
  the outcome is unknown: check business state and never resend.
- **Callback reports explicit failure:** report the callback error and verify
  whether a reversible change was actually applied. Restore only changes this
  task made and that remain unmodified by others; preserve concurrent edits
  and report any external side effect that cannot be undone. Follow
  `authorized-repair.md` for the three-layer verification and handoff.

## Evidence to report

Include the target identity and generation, original execution identifier and
status, inner/outer deadlines, whether a callback was observed, the plugin's
own state/version, the final business result, any gap in coverage, and the
next read-only check. Do not present a scripted simulation as proof that a
real plugin's background callback completed.
