# Connection and safety rules

This file is shared by the nvim-mcp skills. Every skill installs its own copy
as `references/connection-safety.md`, so a skill stays usable when it is
installed alone.

## Choose the most specific entry

Match the request to the most specific skill. Connection recovery and instance
identity belong to `nvim-mcp`; cursor, selection and unsaved content belong to
`nvim-context`; general editor behavior belongs to `nvim-debug`; language
server state belongs to `nvim-lsp-debug`; plugin changes belong to
`nvim-plugin-dev`; timing and plugin conflicts belong to `nvim-performance`.

When a companion skill is not installed, run this skill's core flow and say
which companion would add depth. Do not invent evidence that a missing tool or
resource would have produced.

## Identify the instance first

1. Call `list_instances` for the current project. It returns one record per
   verified process with pid, target, source, aliases, project root and
   version. Pass `all` only when the user named another project.
2. Call `inspect_instance` with the pid or target the user named. It returns
   the identity, the working directory, the loaded-buffer summary and the
   supported probes. A file selector matches only an already-loaded buffer; it
   never opens a file.
3. Call `debug_get_environment` on a `connection_id` when you need the live
   window, cursor, mode or configuration entry of a bound instance.
4. Compare the working directory, buffer name and process identity with the
   project the user named. A socket path or a successful connect alone is not
   proof that the instance is the right one.
5. When several instances share a project, compare pid, working directory,
   buffer and modified state. If the evidence cannot select one instance, ask
   the user. Never take the first connection by default. Ambiguous selections
   return the candidates; report them instead of choosing silently.

Connection IDs are deterministic BLAKE3 hashes of the target string, so the
same target keeps the same ID across sessions. The ID identifies the target,
not the project or the buffer. The session binding adds a generation: the same
ID may point at a replaced process, and only a matching generation proves it is
still the channel you validated.

## Discover and recover connections

- Read `nvim-connections://` for this session's bindings, `nvim-instances://`
  for the verified process set, and `nvim-tools://{connection_id}` for the
  tools of one connection. When the resource interface is unavailable, use
  `list_instances`, `resolve_instance`, `connect` and `debug_get_environment`
  instead. Do not treat an unavailable resource as an empty project.
- `get_targets` lists sockets created by the plugin. Modern Neovim also exposes
  a native runtime socket even when the plugin is absent; `list_instances` and
  `resolve_instance` cover both. `$NVIM` and an explicit `--listen` address
  are also accepted.
- `connect` takes a socket path and verifies the instance identity at bind
  time. Use `connect_tcp` only for TCP targets such as `127.0.0.1:6666`.
- A stale connection reports `error_type: "stale_connection"` and
  `suggested_action: "reconnect"`. Re-run `list_instances`, verify the
  identity, then `reconnect` or connect again. `reconnect` only re-binds the
  original identity; it never attaches a replacement process with the same
  address.
- A timeout on `exec_lua` means the caller stopped waiting. The code may still
  be running. Never replay a timed-out `exec_lua` automatically; ask the user
  or inspect the buffer state first.
- When the MCP server is unavailable, the standalone CLI answers the same
  questions: `nvim-mcp instances list`, `inspect`, `status`, `watch` and
  `resolve`. Add `--json` for machine output. The CLI never registers a
  connection and never starts the service.

## Keep each session separate

HTTP sessions share the process but not their bindings. A manual connection
created in one session is invisible to another session, and losing one session
must not remove or replace the other's connection. After a session is
recreated, rediscover the instance instead of reusing a raw ID from an earlier
conversation. Do not present an address hash as proof of identity across
sessions.

## Guard the selected context

A selection made from a listing can go stale before the write lands.
`navigate` and `read` accept an optional `expected` object with `buffer_id`,
`path` and `changedtick`. The target verifies it in the same call and refuses
with `error_type: "context_changed"` and `suggested_action: "re-read"` when the
document drifted, so a stale selection never edits or quotes another buffer.
Pass `expected` whenever the operation depends on a specific buffer or
revision, and re-read after a refusal rather than retrying the same values.

A timeout reports that the result is unknown. Do not resend a write that may
have landed; re-read the buffer to learn the actual state first.


## Default to read-only

Reading state is the default. Switching windows, changing buffer content,
running configuration, or starting a temporary trace all change the instance.
Before any of those, state the effect, its scope and how it will be cleaned
up, and respect the user's authorization. Do not widen a read request into a
write.

`debug_sandbox` with `user_config`, `custom` or `bisect` runs copied
configuration with the current user's permissions, and clean/minimal runs
with `seed_data_from` or `data_dirs` also need confirmation. Process isolation
is not permission isolation. Use those modes only after the user confirms
that the configuration is trusted: call `action: "plan"`, show the plan and
obtain confirmation, then call `action: "create"` with `confirm_trusted: true`
and the exact `trust_digest` from that plan. If the server returns
`confirmation_required`, show the new plan and ask again instead of retrying
with the old digest. The digest proves the inputs match the plan; it does not
prove the user read the plan and does not freeze file contents at a path.
`data_dirs` are added to the runtimepath in place, not read-only.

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
instance, and a `session_id` is
private to the MCP session that created it. The user can inspect, stop or
revoke capture locally with `:NvimMcpDebugStatus`, `:NvimMcpDebugStop` and
`:NvimMcpDebugRevoke`; a local marker command inserts evidence with local
origin. After a refusal, revocation, expiry, disconnect or target replacement,
do not retry by bypassing the tool or reuse the old session; ask for fresh
consent only if the user wants another capture. Stop and clear when finished,
and treat `pending` or `failed` cleanup as an unproven cleanup warning rather
than success. Capture authorization does not grant arbitrary execution or
input, and a UI capture scope does not grant `debug_ui` input permission.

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

## Branch on server and host capabilities

Check the actual tool schema and resource list before using a newer capability.
Never assume a binary or MCP host matches the skill version.

- **Safe navigation:** call `navigate` with `mode: "show"` (or
  `window: "reuse"`) only when the schema advertises that parameter. If an
  older server lacks the safe-window/preserve-focus fields, return the
  location as line and column text and explain that focus-preserving
  navigation is unavailable. Do not silently fall back to legacy navigation
  that steals input focus.
- **Compact context:** use `get_context` when it is available; otherwise use
  `debug_get_environment`, `list_buffers`, guarded `read` and the active
  selection Lua snippet from `nvim-context`. Never use historical `'<`/`'>`
  marks as an active selection.
- **Review lists:** use `publish_findings` only when the schema advertises
  it and the user asks to publish. If publishing is unavailable, output the
  findings as copyable text in the conversation; do not write Lua through
  `exec_lua` to modify Quickfix or location lists as an automatic fallback.
- **Review marks:** use `review_marks` or `--marks` only when the user opts
  in. If the capability is missing, report positions and diffs as text and do
  not create substitute marks by modifying buffer text.
- **Subscriptions:** subscribe only when the host supports MCP resource
  subscriptions and the server lists the per-connection resources. Without
  subscription support, read resources or call tools on demand; never claim
  that a resident listener is active.
- **Live capture:** use `debug_session` only when the tool schema advertises it
  and the target reports a compatible capture capability. If either side is
  older, say which capability is missing and use static probes or the older
  bounded trace/snapshot workflow; never fabricate an event sequence or
  simulate consent.

- **External sync:** hooks and the `open` command are standalone CLI actions
  the user configures explicitly. Skill installation never edits client
  configuration, enables hooks, enables marks or starts subscriptions. If the
  CLI or hook capability is absent, give the manual `open` workflow or report
  the limitation.

## Separate observation from inference

Regardless of the skill, label every conclusion:

- `observed`: returned by a tool with a `source` of `observed`.
- `inferred`: derived from observed records; say what the derivation is.
- `unknown`: no probe answered the question. Say what is missing and which
  check would close the gap.

Keep `warnings` from tool responses. They describe truncation, missing data
and inference limits. Do not present a truncated or paginated answer as
complete; continue with `page.next_cursor` when the missing page matters.

## Protect unrelated data

Return only the buffer, range, logs and paths needed for the task. Do not
dump unrelated buffers, entire logs, environment variables or long file trees.
LSP logs and message history can contain other projects' paths; read the
smallest tail that answers the question and summarize instead of quoting.

## Report limits

Every result states which instance it came from, which tools or resources were
used, what was not checked, and how to re-check it. When a tool is missing,
say what it would have provided and what remains unverified.


## Authorized live UI access and terminal evidence

UI automation in an isolated experiment is the default path. Prefer
`debug_sandbox` with `ui_backend: "persistent"` (or `"temporary"` for the
legacy one-shot snapshot) and `screen_wait`, `screen_diff` and `screen_assert`
over fixed sleeps, manual pixel guesses or repeated `exec_lua` polling.

Working-instance observation or input requires a separate explicit
authorization through `debug_ui`. Ask the user for the exact target,
permissions (`observe` and/or `input`), and a finite lifetime before calling
`action: "request"`. The local `nvim-mcp.ui` plugin must be installed on the
target and must show the consent prompt; never inject, fake or auto-approve it
in the user's working instance, and never pass caller-supplied approval fields
to bypass it. A handle is bound to the MCP session, target PID/servername,
connection generation and expiry; reconnect, revocation or expiry invalidates
it. Do not attempt to bypass a refused or revoked `debug_ui` authorization by
using `exec_lua`, `nvim_input` or another arbitrary-code tool against the
working instance. `input` permission allows arbitrary editor operations,
including discarding unsaved buffers: warn the user and only use it when
explicitly granted. `detach`/`revoke` releases only this server's own UI; never
close the working process or resize/restart the user's instance.

When a task needs independent terminal evidence, create a PTY or dedicated
Kitty experiment (`ui_backend: "pty"` or `"kitty"`) rather than attaching a
grid UI to a user terminal. Use `observe_terminal`, `capture`, `read_image`
and `recover` independently of the run operation lock and Neovim RPC. Never
replay input whose outcome is unknown (`status: "uncertain"`, `auto_retry:
false`); observe the terminal first and recover only with an explicit selected
control key. Native desktop capture must come from the verified dedicated
window; a missing desktop, missing permission, unverifiable Wayland source or
failed window identity check is reported as a gap, never replaced with a
simulated image or a full-screen grab. Report missing glyph coverage instead
of treating a valid PNG as a visual pass. Image metadata and default logs do
not contain PNG bytes, absolute paths or screen text; read bytes explicitly
with `read_image` only in the owning session.
