# Connection operations and specialized paths

This reference is shipped with the shared base files as
`references/connection-operations.md`. Read only the section that matches the
current task before acting; the general rules stay in
`references/connection-safety.md`.

## Connection identifiers

Tools requiring `connection_id` describe its source: `connect` after
`list_instances`/`resolve_instance`/`inspect_instance`, or an active binding
in `connection_status` / `nvim-connections://`. Omitting it returns
`missing_parameter` (`parameter`, `guidance`) before Lua runs; selection and
permission checks still apply.

## Remote hosts over SSH

When the server is launched over SSH, every path, socket, project root and
sandbox directory is resolved on the remote host. Keep a preconfigured fixed
SSH host alias and launch command; never insert a model-generated path,
credential or shell pipeline into the remote command. Verify the host key with
the user and keep `StrictHostKeyChecking=yes` (unknown keys fail); never
disable host-key verification or store private credentials in examples.

- Prefer `--connect manual` on the remote server, then inspect `get_targets`,
  `list_instances`, `resolve_instance` and the selected instance's remote PID,
  working directory and buffer before connecting. Do not pass a local socket
  path to a remote server and do not fall back to a local instance when SSH,
  the remote binary or the remote plugin is unavailable.
- A non-JSON line before MCP frames (for example a login banner), unknown host
  key, authentication failure, missing binary, ambiguous remote target or
  missing/old plugin is a diagnosable stop condition. Report the distinct error
  and ask for the remote installation or SSH configuration to be fixed.
- Remote capture consent is shown on the remote Neovim UI. The local user
  cannot approve it from the local machine; after an SSH disconnect or remote
  reconnect, rediscover the target and obtain fresh consent. Do not reuse old
  session or handle identifiers.
- A remote sandbox or replay runs with remote paths and remote filesystem
  boundaries. Report the remote host alias, remote version and cleanup receipt,
  and never describe a local loopback or mock SSH run as proof of a different
  host filesystem.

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

## Live capture consent

Transient live capture through `debug_session` is opt-in on the working
instance. Before calling its `start` action, identify the exact target and
generation, choose only the scopes the question needs, and tell the user the
scopes, capture duration and read-only window after a normal stop. The target
must show the local `nvim-mcp.ui` consent prompt. Never inject or fake approval
fields, never set the test automation decision variable in a user instance,
and never use `exec_lua`, `nvim_input` or a UI grant to answer the prompt.
A denial, timeout, missing or old plugin, ambiguous target, busy capture owner
or unsupported scope leaves no half-created session; stop and report the
distinct error. The confirmation covers the requested files, roots, variable
fields, shortcut allowlist, visible-screen text risk and deadlines; grant
nothing beyond that list. Capture protocol 3 (or explicit filtered-error
capability) is required: a protocol-2 plugin is `plugin_incompatible` and must
be updated rather than treated as equivalent. One capture owner exists per
instance, and a `session_id` is private to the MCP session that created it. The
user can inspect, stop or revoke capture locally with `:NvimMcpDebugStatus`,
`:NvimMcpDebugStop` and `:NvimMcpDebugRevoke`; a local marker command inserts
evidence with local origin. After a refusal, revocation, expiry, disconnect or
target replacement, do not retry by bypassing the tool or reuse the old
session; ask for fresh consent only if the user wants another capture. Stop and
clear when finished, and treat `pending` or `failed` cleanup as an unproven
cleanup warning rather than success. Capture authorization does not grant
arbitrary execution or input, and a UI capture scope does not grant `debug_ui`
input permission.

