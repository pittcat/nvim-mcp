---
name: nvim-debug
description: Diagnose keys, options, commands, autocommands, runtime loading, plugin state, messages, Tree-sitter and highlights in a live Neovim instance, with the effective value and its source. Use for general editor behavior faults. Use nvim-lsp-debug for language server attachment, jump or formatting faults and nvim-performance for timing.
---

# General Neovim diagnostics

This skill maps a symptom to a read-only probe, keeps the evidence and reports
what could not be checked. It does not restart Neovim and does not change
configuration.

Read `references/connection-safety.md` first. Read
`references/symptoms.md` for the symptom-to-probe table. For a transient fault
that has already disappeared, read `references/live-debug.md` before
requesting live capture.

## Workflow

1. **Pin the instance.** If no connection is bound, call `list_instances` and
   `inspect_instance` to pick one; confirm the binding with
   `connection_status`. Call `debug_get_environment`. Report the
   `connection_id`, PID, working directory, configuration root and entry, and
   the current buffer. Every later probe must target that same instance. To
   answer a question about a different instance, select it explicitly and
   re-run `debug_get_environment`; never reuse evidence across instances.
2. **Read messages first.** Call `debug_get_messages` with a small `limit`.
   Recent messages often name the failing plugin or command.
3. **Select the probe.** Follow `references/symptoms.md`. Ask the narrowest
   question that can confirm or reject the user's hypothesis.
4. **Page and cite.** List answers carry `page.cursor`, `page.returned`,
   `page.total` and `page.next_cursor`. Continue when the missing page
   matters. Keep each record's `source` and `basis`; do not merge an
   `inferred` record into an `observed` conclusion.
5. **Report.** Give the effective value, where it was set, the evidence, the
   evidence gaps and a concrete re-check step.

## Probe choices

| Symptom | Probe |
| --- | --- |
| Key does nothing or does the wrong thing | `debug_inspect_keymap` |
| Option has an unexpected value | `debug_inspect_option` |
| User command missing or redefined | `debug_inspect_command` |
| Autocommand does not fire | `debug_inspect_autocmd` |
| Module not found or old code loaded | `debug_inspect_runtime` |
| Plugin not loaded, wrong version | `debug_inspect_plugin` |
| Tree-sitter highlight or node looks wrong | `debug_inspect_treesitter` |
| Wrong colour or highlight group | `debug_inspect_highlight` |
| Message or startup error | `debug_get_messages` |
| Compare two states | `debug_snapshot` |

Mapping probes take a `mode` and `lhs`; pass `buffer` and `window` when the
answer may be local. Option probes refuse a window and buffer that do not
belong together. Listing probes never switch windows, run callbacks, execute
commands or load modules.

## Transient faults and live capture

When the user reports that something flashed past, the editor stayed usable
and static probes now show only the aftermath, use `debug_session` instead of
guessing from the current state or repeated polling. Read
`references/live-debug.md` for the full consent, cursor, gap and cleanup
contract, and `references/lua-runtime-debug.md` when the published schema and
target capabilities advertise scoped call tracing (`calls`) or breakpoint
variable snapshots (`variables`).

1. Identify and bind one target first. Ask the user when two instances share
   the project or directory; never choose the first connection.
2. Start with the smallest scopes (`capture: ["events", "errors"]`, optionally
   `ui` or `keys`). Do not request `calls` or `variables` unless the published
   server schema and target capabilities advertise them. Explain the target,
   scopes, duration and read-only window before calling `action: "start"`.
3. The target must show the local confirmation prompt through the
   `nvim-mcp.ui` plugin. A denial, cancellation, timeout, missing/old plugin,
   ambiguous target, busy owner or unsupported scope leaves no session. Capture
   requires protocol 3 (or explicit filtered-error capability); protocol-2
   plugins fail with `plugin_incompatible` before reservation, and
   `collector_install_failed` / `collector_invalid_receipt` mean a collector
   could not prove installation and was rolled back. Stop after any refusal
   and report the exact error; never bypass it with `exec_lua`, `nvim_input`
   or a hidden auto-approval.
4. Ask the user to reproduce the action and run the local marker command if
   useful. Use `action: "wait"` from the returned cursor for a marker, error or
   event; timeout returns the last cursor without stopping capture. Page with
   `action: "read"` and `cursor`, and bound `limit`. Report source/receive
   sequence, window/event/error evidence and any coverage gap. Error entries
   contain only error code/class, safe positions and counts; message text is
   redacted, so do not ask the user to recover a raw search term or command
   from capture evidence. A target queue overflow is an explicit
   `target_queue_overflow` gap with a receive anchor; never compare it directly
   with Rust receive sequences. A P0 capture
   cannot identify a callback that was not recorded: report the caller as
   unknown rather than inferring it from nearby events.
5. When done, call `action: "stop"` and report whether cleanup is `confirmed`,
   `pending` or `failed`; read any frozen page within the read window, then
   `action: "clear"` when the copy is no longer needed. Local commands
   `:NvimMcpDebugStatus`, `:NvimMcpDebugStop`, `:NvimMcpDebugRevoke` and
   `:NvimMcpDebugMark` belong to the user. Revocation, disconnect or expiry
   makes reads and waits fail without returning cached evidence; never reuse
   the session after reconnect.

For a captured transient action that should become a regression check, use
`debug_session` `action: "draft"` and review its steps, `ui_evidence`,
sources, candidate UI assertions and gaps before confirming execution in an
isolated experiment with `debug_reproduce_issue` (`draft` supplied). UI
assertions use only bounded frames pinned to the requested receive range; a
later screen is never borrowed for an earlier range. A gapped draft (including
target overflow or missing/evicted frames) is blocked; fix or reproduce the
missing evidence instead of weakening the check. Expired or cleared sessions
reject drafts with `authorization_expired`, `session_closed`, `draft_changed`
or `draft_not_found` before any step runs. See `references/live-debug.md` for
the draft confirmation fields, error codes and timeout semantics.

## Waiting prompts and custom UI clues

Read `references/interaction-state.md`. Use `get_editor_state`, monitored
`exec_lua` and `execution_status` to report connection, probe response,
editor interaction and the original request result separately, with sample
timing and evidence source. Mode `r` is a hit-enter candidate, `rm` a pager,
`r?` a confirmation selector and `c` a command-line clue. Only the layered
local grants in the reference allow guarded Enter for a confirmed hit-enter
prompt on a working instance with the local plugin capability. Pager,
confirmation, password, input, override, auth and selection prompts are
always handed to the user. A custom floating window or input box is a
diagnostic clue, never authorization to type; `debug_ui` still needs its own
explicit grant. A probe timeout is unknown. Connection loss or replacement
invalidates old execution IDs, and a timed-out request must be verified
before any retry.

## Runtime call tracing and breakpoint snapshots (P1)

Only when the server and target plugin publish these capabilities, narrow a
`debug_session` scope to an explicit file/root (and variable name allowlist
for `variables`) and use `debug_breakpoint` / `debug_stack` to inspect frozen
raw locals and upvalues at a hit. Hits continue automatically: the working
editor is never paused. Respect `hook_conflict`, `hook_replaced`,
`source_changed`, `unauthorized_variable`, `denied_variable`, `hit_evicted`
and `invalid_ref` without working around them with `exec_lua` or raw hooks.
Authorized paths are canonical real paths: symlinks escaping an approved root
are rejected with `path_outside_scope`; only authorized frames and nested
fields are returned. A modified-and-reloaded source reports `source_changed`
and discards the affected hit even before any `list` call.
For older server/plugin pairs, report the missing capability and use static
probes or bounded `debug_trace`; label unknown callbacks `unknown` and never
invent line numbers or values. Read `references/lua-runtime-debug.md` for the
complete source-identity, JIT flush, hook ownership and replay contract.

## Temporary observation

Use `debug_trace` only when the static probes cannot answer whether an event
fires:

1. `action: "start"` with the smallest `events` list, an optional `buffer`,
   `duration_ms` (default 30000, maximum 120000) and `capacity`.
2. Reproduce the action once, then `action: "get"` with the returned
   `trace_id`, following `page.next_cursor` as needed.
3. `action: "stop"` to freeze the record. The frozen record is retained for
   `retention_ms` and then released. A stop succeeds only when the response
   reports `stopped: true` and the trace state is `stopped`. If the target
   record is already gone (natural expiry, retention end or a target-side
   clear), the state is marked `expired`, `known`/`stopped` are false and a
   warning gives the reason; do not report that as stopped successfully.
   Repeating stop on a stopped or expired trace reports it is already in that
   state.
4. `action: "clear"` when the record is no longer needed. Report a clear
   failure instead of assuming cleanup.

A trace records that an event fired, not how often a registered callback ran.
Event payload text is truncated. A trace that reaches its duration without
`stop` removes its listeners and data; disconnecting or replacing the
connection clears every trace that shares it. A trace belongs to the session
and instance that created it: do not collect samples from a replaced
connection, and report a trace broken by a disconnect as interrupted rather
than as new timing evidence.

Use `debug_snapshot` to compare configuration states: create a snapshot,
change or restart, create another, then `action: "diff"`. Snapshots stay
comparable after the connection is gone. Treat truncated sections and unnamed
buffers listed as `uncomparable` as unknown, not as changes. Snapshot
`action: "delete"` is idempotent: check `deleted`, which is `true` only when a
snapshot was removed and `false` on a repeat delete; verify other snapshots
remain in `action: "list"` instead of treating a repeated `false` as an
error.

## Quickfix and review lists

Use `get_quickfix` and `get_location_list` to read errors or review entries
without changing the editor. Report the list ID, title, current index and
total size. Text-only messages and invalid entries are preserved but are not
jumpable; entries with a virtual column keep their native column meaning and
are never auto-jumped. Continue list pagination with `next_cursor`. If the list
is replaced while paging, the tool returns `list_changed`; restart from the
first page and say that the earlier page is stale.

Call `publish_findings` only when the user asks to publish findings to
Neovim and the tool schema advertises it. If it is missing on an older
server, output the findings as copyable text instead; do not replace it with
Lua writes through `exec_lua`. Validate paths, expected versions and ranges in
the batch first; one invalid finding rejects the whole batch with no change to
the current list.
Tell the user that publishing replaces the current Quickfix or location list,
that the previous list stays in native history subject to Neovim's history
capacity, that no window is opened automatically, and that the list is shared
by everyone using the same instance. Use `get_location_list` for a
window-specific list instead of assuming independence from Quickfix.

## Review marks

When the user asks where edits or review findings are, or asks to clear
markers, use `review_marks` with `list`, `next`, `prev`, `jump` or `clear`.
Marks live in a dedicated namespace and never modify source files or buffer
text. `publish_findings` creates review marks only when the user explicitly
requests them by passing `review_marks: true`; hook marks require the opt-in
`--marks` flag. Clearing accepts `batch_id` (optionally with `buffer`) or
`all: true` for full cleanup. Report the affected batch, mark count and
remaining batches. Distinguish agent attribution from external changes:
path-only hook events, conflicting buffers, missing baselines and over-budget
diffs must not be reported as agent modifications. Saving a buffer clears its
modification marks while review marks stay until cleared by batch.

## Escalation

- Language server attachment, jump, diagnostics or formatter faults: switch to
  `nvim-lsp-debug`.
- Reproducing a failure in isolation or comparing plugin sets: switch to
  `nvim-plugin-dev`.
- Startup time or callback cost: switch to `nvim-performance`.

## Output

- The effective value and its definition location.
- The probe and the `basis` for each claim.
- Truncation, pagination and `warnings`.
- The remaining hypothesis and the exact next check.

## Limits

- A static probe cannot prove that a callback ran; use `debug_trace` for a
  bounded event check or `debug_session` for a transient live capture. P0
  capture records that an event/window/error appeared; it does not name the
  callback that ran.
- Plugin state comes from the loaded manager's own table; an unsupported
  manager yields directory evidence with an unknown load state.
- Highlight and Tree-sitter answers only use parsers already attached to the
  buffer; the live instance is never modified to create one.
- State clearly when a client-side behavior cannot be reproduced from the
  MCP side.
- Messages, traces and probe results come from one instance. Do not merge
  them across two editors, and do not attribute a message from one instance
  to another project. When several instances share a project, say which PID
  and `connection_id` produced each finding.


## Visible UI faults and evidence

When the symptom is what the screen shows (text reconstruction, floating
windows, cursor/mode, menu state), collect frame evidence instead of inferring
from buffer text alone:

1. Prefer an isolated experiment. For a repeated interaction use
   `debug_sandbox` with `ui_backend: "persistent"`; for a one-off legacy
   snapshot use the default temporary `screen` step. Read the initial frame,
   send keys or run the interaction, then use `screen_wait` (`text_present`,
   `text_absent`, `next_refresh`, `changed`, `idle`) rather than fixed sleeps.
   Compare frames with `screen_diff` against an explicit baseline and fail
   with `screen_assert` (which also reports current-page float geometry and
   z-order occlusion). A timeout reports the condition and the last trusted
   frame; a stale or evicted frame reference must be reported and rebuilt, not
   silently replaced.
2. On the working instance, do not attach a grid UI without authorization.
   Use `debug_ui` only after the user explicitly approves the exact target and
   `observe`/`input` scope through the local `nvim-mcp.ui` prompt; detect
   revocation/expiry/disconnect as authorization failure. Never bypass a
   refusal with `exec_lua`.
3. For terminal/font/color faults or when RPC is blocked, use a separate
   `ui_backend: "pty"` (or dedicated `"kitty"`) experiment: `observe_terminal`
   and `capture` add independent evidence; `read_image` returns bytes only on
   explicit request; `recover` sends one selected control key and never
   replays prior input. Report missing glyphs, unavailable desktop or missing
   capture permission as unverified instead of accepting blank/box images.
4. For plugin/config faults use `debug_check_health` summary to distinguish
   missing installation, not-collected probes, partial failure and real
   errors; keep startup messages, provenance and duplicate counts.

Read `references/ui-automation.md` for the shared parameter and recovery
contract. For visible faults:

- Use `region` (`row`, `col`, `width`, `height`, zero-based right-open) and
  `text_at` for localized literal checks, and `pattern` for per-line regular
  expressions inside the screen or region (`pattern` and `text` are mutually
  exclusive; matching never crosses lines). Wide-character continuation cuts
  return `region_boundary` / `wide_char_boundary`; never silently widen the
  check.
- On terminal backends (`pty`, `kitty`), assert only visible terminal
  evidence. Float geometry, mode and an unavailable cursor return
  `unsupported_capability`; a closed terminal while waiting for text absence
  returns `source_lost`, not absence.
- Read failure evidence from the same frame (`frame_id`, `backend`, `step`,
  `position`, `expected`, `actual`, `elapsed_ms`, bounded `excerpt` up to 5
  lines / 4 KiB). A timeout without any complete frame has
  `has_evidence: false`. Keep the working instance read-only: verify
  repeated or invasive UI faults in a sandbox instead of attaching a live UI
  without explicit approval.
- Distinguish business failures (`verdict` / step status with stable
  `error_type`) from JSON-RPC protocol errors (invalid arguments, action-level
  unsupported capability, authorization refusal). Screen resources are
  read-only, session-isolated and do not renew TTL; subscribe only to
  `.../screen` and re-read after each coalesced notification.
