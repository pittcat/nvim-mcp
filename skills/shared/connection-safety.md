# Connection and safety rules

This file is shared by the nvim-mcp skills. Every skill installs its own copy
as `references/connection-safety.md`, so a skill stays usable when it is
installed alone.

## Choose the most specific entry

Match the request to the most specific skill. Connection recovery and instance
identity belong to `nvim-mcp`; cursor, selection and unsaved content belong to
`nvim-context`; general editor behavior belongs to `nvim-debug`; theme colors,
palette usage and contrast belong to `nvim-theme-dev`; language server state
belongs to `nvim-lsp-debug`; plugin changes belong to `nvim-plugin-dev`; timing
and plugin conflicts belong to `nvim-performance`.

When a companion skill is not installed, run this skill's core flow and say
which companion would add depth. Do not invent evidence that a missing tool or
resource would have produced.

## Identify the instance first

1. Call `list_instances` for the current project. It returns one record per
   verified process with pid, target, source, aliases, project root and
   version. Pass `all` only when the user named another project; add a custom
   socket path via `targets` or `resolve_instance` `target` (empty keeps
   defaults; `all` only filters projects; no binding). `warnings`/`complete`
   separate no candidates, unverified candidates and unfinished probes.
2. Call `inspect_instance` with the pid or target the user named. It returns
   the identity, the working directory, the loaded-buffer summary and the
   supported probes. A file selector matches only an already-loaded buffer; it
   never opens a file.
3. Compare the working directory, buffer name and process identity with the
   project the user named. A socket path or a successful connect alone is not
   proof that the instance is the right one.
4. When several instances share a project, compare pid, working directory,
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

## Repeated debugging

Source visibility, `package.loaded` caches and residual side effects
(autocommands, timers, `vim.schedule` callbacks, `vim.g.loaded_*` guards)
are separate. Reload only visible declared files without leftovers; use a
fresh experiment after failed loads, new dependencies, copy-mode edits or
setup reset. Never clear the working instance. Observe changes with a fresh
marker, one edit and bounded later reads across `vim.schedule`/`on_lines`;
report the last value and clean up. Keep `TextChanged` timing differences
unproven until observed.

## Timeouts and unknown outcomes

A timeout on `exec_lua` or another operation means the caller stopped waiting.
The code may still be running inside Neovim. Never replay a timed-out write
automatically; inspect the buffer or business state first. When a result is
unknown, report it as unknown and verify side effects before retrying or
deciding anything else.

## Never bypass a refusal

Authorization, consent and sandbox refusals are stop conditions. Do not answer
a local prompt through `exec_lua`, `nvim_input`, a hidden auto-approval, or by
injecting approval fields. A missing grant or capability is reported as such;
ask the user for the smallest explicit scope only when the task needs it.
Tool-specific procedures and error names for remote hosts, live capture and
UI access start in `references/connection-operations.md`; the skill entry names
any further reference this skill distributes for the current task.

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
- **Theme colors:** use the `theme_*` tools only when the schema advertises
  them (the contrast check needs no connection). Working-instance theme
  queries are read-only; verify rendering in an owned persistent sandbox and
  never edit the working theme through a read request. Report missing tools or
  unsupported backends instead of fabricating HEX values or bypassing them
  with `exec_lua`.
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
Never include credentials, tokens or unrelated configuration values in probe
output; query only the fields the symptom needs.

## Report limits

Every result states which instance it came from, which tools or resources were
used, what was not checked, and how to re-check it. When a tool is missing,
say what it would have provided and what remains unverified. Specialized
safety procedures for SSH hosts, live capture, Quickfix/marks, temporary
observation and live UI access start in `references/connection-operations.md`;
read that section and any task-specific reference the skill entry names
before the first side effect in that area.
