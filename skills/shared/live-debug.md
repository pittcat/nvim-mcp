# Live transient-fault capture and runtime diagnosis (P0–P1)

Use `debug_session` for a fault that already happened or flashes past before
static probes, `debug_trace` or `debug_snapshot` can answer. It records a
bounded copy of filtered events, redacted error metadata, approved normal-mode
shortcut actions and, when explicitly granted, UI frames from one working
Neovim instance. It does not pause the editor, replace a sandbox, execute
arbitrary code or add a callback attribution mechanism. Follow
`references/connection-safety.md` and the live capture consent rules in
`references/connection-operations.md` before starting.

## Before starting

1. Identify and bind one instance through `nvim-mcp` evidence: verified pid,
   working directory, buffer and connection generation. A socket path alone is
   not proof. If two instances share the directory or project, stop and ask
   the user to choose an explicit connection; every candidate must report no
   collector until then.
2. Check the advertised `debug_session` schema and target `capabilities`. A
   scope listed as unsupported (`calls`, `variables`, or a missing P1
   capability) must not be requested or promised as an available workflow.
   Capture requires capture protocol 3 (or explicit filtered-error capability);
   an older protocol-2 plugin is rejected with `plugin_incompatible` before a
   reservation, so ask the user to update `lua/nvim-mcp` on the target instead
   of downgrading the filtering boundary. The original standalone `debug_ui`
   grant remains a separate tool and does not replace capture consent.
3. Choose the smallest scopes that answer the question:
   - `events` and `errors` are the default for "it flashed and disappeared";
   - `keys` records only allowlisted normal-mode shortcut action identifiers,
     never raw typed text, insert-mode keys or the caller;
   - `ui` attaches the server's own temporary UI frame observer; it is separate
     from `debug_ui` input/observe grants and never grants input;
   - `variables` requires the P1 breakpoint-snapshot capability when the server
     and target plugin both publish it; it is never implied by `events`;
   - `calls` requires the P1 scoped call-tracing capability when the server and
     target plugin both publish it. On an older server/plugin, report the
     missing capability and keep a callback's identity `unknown` instead of
     requesting an unsupported scope.
4. Explain the requested target, scopes, duration and the read-only window
   before starting. The target must show the local `nvim-mcp.ui` confirmation
   prompt. Never set or simulate `nvim_mcp_ui_auto_decision`, inject approval
   fields, use `exec_lua` to answer the prompt or work around a denial.
5. There is one capture owner per instance. A second client receives
   `capture_busy`; it must not stop, read or clear the first owner's session.

## Start, wait and read

A start request names the target `connection_id` (or explicit `target`), the
`capture` scopes, `duration_ms` and optional `filters`. Use the schema's exact
parameter names. The response contains `session_id`, `handle_id`, the bound
target/connection/generation, granted scopes, deadlines, capabilities, the
`read_grace_ms` read-only window after a normal stop and cleanup state. Keep
the session bound to the MCP session and target generation that created it.

```json
{
  "action": "start",
  "connection_id": "<connection_id>",
  "capture": ["events", "errors"],
  "duration_ms": 120000
}
```

Refusals are distinct and leave no half-created owner: denial/cancel reports
`permission_denied` or `capture_denied`; an unanswered prompt is an approval
timeout; missing/old plugin reports `plugin_missing` or
`plugin_incompatible`; ambiguous targets fail before reservation; unsupported
scope reports `unsupported_capability`; a failed collector reports
`collector_install_failed` or `collector_invalid_receipt` (missing, partial,
nil or thrown collector start) and rolls back owned listeners. Stop after a
refusal. Ask for an
explicit new authorization only when the user requests a retry; never switch
to `exec_lua`, `debug_ui` input or another tool as a silent substitute.

Ask the user to reproduce the fault and, when useful, run a local mark on the
target: `:NvimMcpDebugMark <label>`. A mark typed by the Agent is recorded with
origin `agent`; the target-side mark has origin `local`. Neither proves what
the user intended by itself. Wait from the last cursor for a marker, error or
event with `wait`; a timeout returns `timed_out: true` and the last cursor
without stopping capture, so narrow the question or report the gap instead of
inventing an event.

```json
{
  "action": "wait",
  "session_id": "<session_id>",
  "after": 0,
  "until": ["marker", "error"],
  "timeout_ms": 30000
}
```

Read the summary first, then page with `cursor` and `limit` (at most 100
records and 64 KiB per page). Each event carries its type, source sequence,
source clock, receive sequence and the fields relevant to that channel; a
cross-channel ordering is by receive sequence, not proof of causation. Use
`around_event` to inspect bounded context. A cursor is bound to the session,
filter and query upper bound; appending events does not move an earlier page.
If a cursor would skip evicted data, the response is `evicted` with the
available range, so restart from that range and report the loss. A gap entry
(`coverage_gap`, collector error, message reset, target queue overflow or
truncation) is evidence of missing coverage, not silence. Error evidence keeps
only the error code/class, safe file/line locations and counts; the original
message body (search terms, command text, exception text) is redacted before
it enters the target queue and is never available in reads, waits, status,
drafts or logs. A target queue overflow is recorded as a
`target_queue_overflow` gap with a receive-sequence anchor; do not compare its
target source sequence directly with Rust receive sequences. Never present a
truncated summary as complete.

```json
{
  "action": "read",
  "session_id": "<session_id>",
  "limit": 50
}
```

UI scope publishes the latest complete frame through `status` while the
session is active. During capture the server also keeps bounded copies of
trusted complete frames tied to receive-sequence anchors and event ids; a
draft over an explicit `from_seq`/`to_seq` range uses only frames captured for
that range (never a later screen), and the frozen copies remain readable
during the authorized read window after a normal stop. Capture the frame
identity, dimensions, mode, cursor and lines before clearing if screen
evidence matters. For repeated UI assertions
or any input, use an isolated `debug_sandbox` experiment or an explicitly
approved `debug_ui` grant instead. A transient window's WinNew/WinClosed
events carry its window id; the absence of a callback in those records means
the caller is unknown, not that one of the surrounding callbacks caused it.

A draft request (review the response before any replay):

```json
{
  "action": "draft",
  "session_id": "<session_id>"
}
```

## Stop, cleanup and revocation

A normal `stop` releases target listeners, the dedicated UI and channel, and
freezes the already collected copy for at most 60 seconds or the remaining
authorization lifetime, whichever is smaller. Read the frozen copy within
that window if needed. `clear` is irreversible and discards the copy. Report
the cleanup state exactly:

- `confirmed` means the target receipt or an independent absence check
  proved the owned listeners, UI and dedicated channel are gone;
- `pending` means cleanup could not be confirmed in time; say the target is
  not proven clean, do not report success, and tell the user which local
  command or reconnect check will resolve it;
- `failed` names the failed step and leaves the warning visible.

Local target commands are under the user's control: `:NvimMcpDebugStatus`
shows the active authorization, `:NvimMcpDebugStop` stops capture locally and
`:NvimMcpDebugRevoke` revokes local consent. Revocation, authorization expiry,
disconnect, MCP session destruction or a replaced connection generation makes
later waits and reads fail with `authorization_revoked` or
`authorization_invalidated`; return no cached evidence after such a response.
After reconnect, select and bind the target again and ask for fresh consent.
Never reuse an old `session_id` or `handle_id` across a reconnect.

```json
{
  "action": "stop",
  "session_id": "<session_id>"
}
```

```json
{
  "action": "clear",
  "session_id": "<session_id>"
}
```

## Explaining the result

Separate observed facts from inference. For example, observed evidence may be:
"WinNew and WinClosed carried window id 1001 at receive sequences 12 and 18;
the local user mark at sequence 20 was followed by error text E5108 at
sequence 21; the UI scope recorded the final frame." An inference may be: "the
transient float likely came from a timer callback", clearly labelled
`inferred`, with the missing callback identity named as `unknown`. P0 event
capture proves that an event or error was visible; it does not prove which Lua
callback ran. Ask for a narrower reproduction or use P1 call/breakpoint tools
only when the published schema and installed skill advertise them. Finish with
the selected target, scopes, deadlines, sequences cited, gaps/eviction,
cleanup status and the exact next check.

## Scoped call tracing and breakpoint snapshots (P1)

When the published schema and target capabilities advertise `calls` or
`variables`, use them only for the narrowest authorized file or source root.
`calls` records `call_enter`/`call_return` pairs for configured files with a
real loaded source identity and explicit `call_incomplete` outcomes for
exceptions and tail calls; an external hook causes `hook_conflict` and a
mid-session replacement is reported as `hook_replaced` coverage gap. LuaJIT
compiled traces require the runtime's `jit.flush` fallback, whose cost is
reported rather than hidden. A same-name copy outside the scope must produce
no events, and a changed source path reports `verified: false` instead of a
guessed line.

`variables` enables `debug_breakpoint` line hits that copy bounded raw
locals/upvalues and immediately continue execution; the working editor is
never paused. Authorized files and roots are resolved to canonical real paths:
a symlink inside a root that points outside, a directory link that escapes,
or an unresolvable path is rejected with `path_outside_scope`. Reads are
limited per frame to authorized files and names; frames outside the approved
scope expose only safe location metadata and no locals or upvalues. Nested
sensitive field names are removed at every depth. Read frozen frames with
`debug_stack` by `hit_id`, `frame_id` and `ref`; references are bound to the
hit and cross-frame or unauthorized requests fail without data. No expression
evaluation or metamethod invocation is performed. `max_hits` auto-completes
the breakpoint, stale sources are removed with `source_changed` (including
when the file is modified and reloaded before any `list` call), and old hits
return `hit_evicted`. On older
server/plugin pairs report the missing capability and use static probes,
`debug_trace` or `debug_snapshot`; do not fabricate attribution or inject
hooks through `exec_lua`. For the complete runtime contract see
`lua-runtime-debug.md` in the installed references when present.

## Draft replay and verification (P1)

A capture is evidence; it is not automatic permission to replay. After the
user has reproduced a transient action and the UI scope or approved shortcut
keys captured enough context, call `debug_session` with `action: "draft"`
(optionally `from_seq`/`to_seq`). The response is a reviewable draft: `steps`
lists candidate replay primitives, `step_events` maps each step to its key or
UI-frame source and receive sequence, `candidate_assertions` names assertions
derived from captured trusted fixture markers, and `gaps` lists anything that
cannot be converted safely.

Any gap — evicted or out-of-range records, target-queue overflow, missing or
evicted UI frames, insert/command/terminal/paste input, synthetic keys,
unmatched or recursive shortcut mappings, untrusted error-log text, or
non-replayable call evidence — must be shown to the user and makes
`auto_executable` false. Error-log text is never executed as a command or
script. A draft with gaps is refused by `debug_reproduce_issue` with
`draft_gaps_blocked` before any step runs. Drafts record `ui_evidence` and bind
`step_events`, assertions and `draft_hash` to the selected receive range.

To execute a gap-free draft in an isolated experiment created with
`debug_sandbox`, pass the draft's exact `steps` and a `draft` confirmation
object containing `session_id`, `draft_hash`, `config_digest` (the experiment
plan's current `trust_digest`) and `confirm: true`. Missing confirmation returns
`confirmation_required`; a changed plan digest returns `configuration_changed`;
changed, tampered, expired or cleared draft steps return `draft_changed`,
`draft_not_found`, `authorization_expired` or `session_closed`. The capture
session is re-checked at validation and again at execution admission after all
asynchronous preparation, so an expired read window, revocation, cleared
session or replaced generation cannot start the first step; close and clear
are ordered before or after that admission, never silently after it. A replay
timeout stops
at the failed step, reports its index and status, and does not run later steps;
destroy the experiment and report cleanup. Compare an original failing version,
a candidate fixed version and a reverted version on the same scenario rather
than treating one passing run as proof. Legacy `debug_reproduce_issue` calls
without `draft` keep the original response shape and validation path.


## Gap-free drafts as reduction input

A reviewed gap-free draft can seed `debug_reduce_repro` with `source:
"recording"`, `session_id`, `draft_hash`, the draft's exact `steps` and a
confirmed `experiment_id` (or reviewed `spec` with `confirm_trusted` and
`trust_digest`). Pass the executing experiment's `trust_digest` as
`config_digest` when binding the reviewed configuration; `capture_config_digest`
contains the capture environment and is not a substitute. Any gap keeps the
draft refused with `draft_gaps_blocked` and launches no trial; a missing,
expired, cleared or revoked session returns `draft_not_found`,
`authorization_expired`/`session_closed` or `draft_invalidated`. Planning is
read-only; starting reduction requires a fresh `plan_id`, `plan_digest` and
`confirm: true`, and changing the draft, configuration, policy or budget
requires a new plan.
