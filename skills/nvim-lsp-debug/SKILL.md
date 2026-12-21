---
name: nvim-lsp-debug
description: Explain why a language server is not attached to a buffer, why go-to-definition or diagnostics fail, or which formatter would run, using the buffer's attached clients, root directory and capabilities. Use for LSP-specific faults. Use nvim-debug for keys, options, autocommands and highlights, and nvim-plugin-dev for reproducing a fix in isolation.
---

# Language server diagnostics

This skill answers one question: what does the LSP layer of the current buffer
actually look like, and which of its parts explains the failure? It never
starts a client and never formats a file.

Read `references/connection-safety.md` first. For remote hosts or connection
operations read `references/connection-operations.md` before acting. For
runtime variable snapshots or call tracing see
`references/lua-runtime-debug.md`.

## Workflow

1. **Pin the instance, buffer and workspace.** If no connection is bound, use
   `list_instances` and `inspect_instance` to pick the intended editor. Call
   `debug_get_environment` and keep the `connection_id`, PID, working
   directory and the buffer ID and file type. Call `list_buffers` when the
   user did not name the buffer. Re-run `debug_get_environment` after the
   binding changes; two editors can open the same project, so never carry
   client or diagnostics evidence from one instance to the other.
   Use `get_context` when you only need the compact versioned diagnostic counts
   and semantic scope chain in one call; it still leaves full diagnostics and
   attachment evidence to `debug_inspect_lsp`.
2. **Inspect the LSP state.** Prefer `diagnose` with `topic: "lsp"` and
   `target: {"buffer": <id>}`: it distinguishes registered clients from
   attached clients, lists capabilities and reports a missing server record as
   `unknown`/`partial` rather than guessing. Use `expand` for the client
   evidence and `since_revision` for changes. If `diagnose` is absent, call
   `debug_inspect_lsp` with `buffer` (buffer ID) and no `log_tail` by default.
   Read:
   - attached clients and their IDs;
   - the configuration root for the buffer;
   - command availability for each client;
   - declared capabilities, especially `definition` and formatting;
   - diagnostics and formatter candidates.
3. **Classify the failure.** Distinguish:
   - **not attached**: no client is attached to this buffer; the file type,
     root directory or `FileType` autocommand is the likely cause;
   - **command missing**: a client is configured but its executable is not
     found; check `debug_inspect_runtime` and the client command path;
   - **capability absent**: the attached client does not declare the
     capability the user expects; the server may not support it;
   - **diagnostics or formatter mismatch**: the client is present but the
     result comes from another client or from no client.
4. **Read the log only when needed.** When steps 2 and 3 are not enough, pass
   `log_tail` (at most 200 lines). Only the last 64 KiB of the LSP log is
   read; a larger file or fewer returned lines adds a warning. Summarize
   instead of quoting unrelated paths.
5. **Report.** Give the buffer, the attached client list, the root directory,
   the capability evidence, the most likely cause class and the next check.
   Say explicitly what remains unknown.

## Prefer existing LSP evidence over runtime snapshots

When `debug_inspect_lsp`, diagnostics, existing LSP logs or read-only probes
already answer the question, do not request a `variables` snapshot or start a
breakpoint. There is no need to inspect Lua locals for an LSP attachment,
capability or formatter question. If the user later needs runtime values,
narrow the question and use an explicitly authorized scope/allowlist; never
expand permissions just because an LSP probe was inconclusive.

## What not to do

- Do not restart Neovim, restart the client or reinstall a server to "try
  again". Those are user actions with side effects; propose them instead.
- Do not run a formatter or a write command.
- Do not treat an empty diagnostics list as proof that the server works; it
  may mean no client is attached.
- Do not read a full LSP log. Use `log_tail` and the warnings.
- Do not switch the current window or buffer to make a probe easier.

## Root and attachment evidence

A client attaches to a buffer when the file type matches a configuration and
the buffer lies under the configuration root. When the root is the wrong
project, the client can attach with the wrong settings or not attach at all.
Report the root returned by the probe and compare it with the project root
from `debug_get_environment`.

## Several clients

More than one client may attach to the same buffer. Report each client
separately and state which one supplies `definition`, diagnostics or the
formatter. Do not merge capabilities from different clients. In the same
spirit, do not merge LSP state from different instances: a client attached in
one editor proves nothing about a buffer open in another, even when the buffer
path and project match.

## Diagnostics and review lists

When the host supports resource subscriptions, `nvim-diagnostics://{connection_id}`
can be subscribed to for change notifications; re-read it after a notification
to obtain the updated counts and bounded items. `nvim-session://` and
`nvim-selection://` are useful alongside it for context. Subscriptions carry
only the changed URI, are scoped to the session and connection generation, and
do not survive disconnect or a replaced process. If subscriptions are
unavailable, call `debug_inspect_lsp` or `get_context` again instead of
claiming that live updates will arrive.

When the user asks to collect language-server diagnostics or publish review
findings, first read the live state with `debug_inspect_lsp` and the source
with `read`. Do not turn a read-only diagnostic question into a publish.
After the user explicitly asks to publish, call `publish_findings` with
zero-based lines and UTF-8 byte columns, passing `expected` from evidence you
just read when the answer depends on a specific revision. A version drift
returns `context_changed`; re-read instead of retrying stale values. An
invalid item rejects the whole batch and leaves the current list unchanged.
If an older server does not expose `publish_findings`, return the findings as
copyable text and report the limitation; never write Lua through `exec_lua`
to publish lists automatically.

Read an existing list with `get_quickfix` or `get_location_list`, reporting
native column caveats for virtual columns and text-only entries. Publishing
replaces the current list, keeps the previous list in native history subject
to Neovim's capacity, opens no window and is shared across sessions using the
same instance.

## Escalation

- A key, option or autocommand fault that only looks LSP-related: use
  `nvim-debug`.
- A reproducible failure that needs a clean configuration: use
  `nvim-plugin-dev` with an isolated experiment.
- Startup or callback cost after the client is attached: use
  `nvim-performance`.

## Limits

- The probe reports the current state; it cannot prove why an earlier
  attachment failed after the fact.
- Command availability is a local check; it does not prove that the server
  starts successfully.
- A missing capability is not automatically a bug in nvim-mcp; it may be the
  server's design.
- Client-side behavior that cannot be reproduced through the MCP tools is
  reported as unverified.
- The report is bound to one instance and one buffer. State the PID and
  buffer ID with the conclusion, and re-probe instead of reusing an earlier
  answer after the user switches buffer, project or instance.
