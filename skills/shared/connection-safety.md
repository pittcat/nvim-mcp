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

1. Call `debug_get_environment` for the chosen `connection_id`. It returns the
   Neovim PID, version, configuration root and entry, launch arguments,
   working directory, window, buffer, cursor, mode and capabilities.
2. Compare the working directory, buffer name and process identity with the
   project the user named. A socket path or a successful connect alone is not
   proof that the instance is the right one.
3. When several instances share a project, compare PID, working directory,
   buffer and modified state. If the evidence cannot select one instance, ask
   the user. Never take the first connection by default.

Connection IDs are deterministic BLAKE3 hashes of the target string, so the
same target keeps the same ID across sessions. The ID identifies the target,
not the project or the buffer.

## Discover and recover connections

- Read `nvim-connections://` for the active connections and
  `nvim-tools://{connection_id}` for the tools of one connection. When the
  resource interface is unavailable, use `get_targets`, `connect` and
  `debug_get_environment` instead. Do not treat an unavailable resource as an
  empty project.
- `get_targets` lists sockets created by the plugin; pass a socket path to
  `connect`. Use `connect_tcp` only for TCP targets such as
  `127.0.0.1:6666`.
- A stale connection reports `error_type: "stale_connection"` and
  `suggested_action: "reconnect"`. Re-run `get_targets`, connect again and
  re-verify the instance identity before continuing.
- A timeout on `exec_lua` means the caller stopped waiting. The code may still
  be running. Never replay a timed-out `exec_lua` automatically; ask the user
  or inspect the buffer state first.

## Default to read-only

Reading state is the default. Switching windows, changing buffer content,
running configuration, or starting a temporary trace all change the instance.
Before any of those, state the effect, its scope and how it will be cleaned
up, and respect the user's authorization. Do not widen a read request into a
write.

`debug_sandbox` with `user_config`, `custom` or `bisect` runs copied
configuration with the current user's permissions. Process isolation is not
permission isolation. Use those modes only after the user confirms that the
configuration is trusted, and pass `confirm_trusted` bound to the plan digest.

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
