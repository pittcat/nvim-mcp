---
name: nvim-mcp
description: Connect an MCP client to the Neovim instance for the current project, prove which instance was selected, list the available tools, and recover an empty or stale connection. Use when the user asks to connect, attach, list Neovim instances, or when another tool reports a missing or stale connection. Do not use for reading buffer content (use nvim-context) or for diagnosing editor behavior (use nvim-debug).
---

# Connect and verify

This skill establishes a connection and proves that it points at the instance
the user meant. It does not read or change buffer content beyond the
identification fields returned by `debug_get_environment`.

Read `references/connection-safety.md` first. It defines instance
identification, the resource fallback and the read-only default.

## Workflow

1. **Name the project.** Ask for or confirm the project root the user is
   working in. The user may also name a concrete socket or TCP target.
2. **List candidates.**
   - Read `nvim-connections://` for existing connections.
   - If nothing is registered, call `get_targets` to list plugin sockets.
     Sockets are named `/tmp/nvim-mcp.<escaped-project-root>.<pid>.sock`.
   - For a TCP endpoint use `connect_tcp`; for a socket path use `connect`.
3. **Select by evidence.** For each candidate, compare the working directory
   and configuration root from `debug_get_environment` with the project. Also
   compare PID and the current buffer when several instances share the
   project. Ask the user when the evidence is ambiguous; do not use the first
   connection by default.
4. **Report the basis.** Return:
   - the connection ID and target;
   - the Neovim PID, version, configuration root and entry, working
     directory, and the sanitized launch summary (`clean`, whether `--listen`
     was used, number of start-up commands). Do not request or echo the raw
     process arguments; they can carry unrelated paths or sensitive values
     from start-up commands;
   - the current buffer, window and cursor;
   - the available tools, from `nvim-tools://{connection_id}` or, when that
     resource is unavailable, the static tools plus the dynamic tools
     reported for the connection.
5. **Continue or hand off.** Point the user to the specific skill for the next
   step instead of doing unrelated reads here.

## Empty connection

A successful registration only proves that the MCP client can start the
server. An empty connection list means no live Neovim target was found; it
does not mean the project is connected.

1. Check that Neovim is running in the project.
2. Check that the plugin is loaded and `require("nvim-mcp").setup({})` ran.
   The plugin calls `vim.fn.serverstart()` with a project-derived path.
3. Re-run `get_targets`. If the socket is missing, start Neovim with
   `--listen` for a manual target.
4. Connect and repeat the verification in step 3 of the workflow.

## Stale connection

When a call returns `error_type: "stale_connection"` with
`suggested_action: "reconnect"`, re-run `get_targets`, reconnect and verify
the instance again. A reconnect keeps the deterministic connection ID for the
same target, but the process behind it may be a new Neovim. Re-check the PID
and working directory before reporting success.

Never replay a timed-out `exec_lua` automatically. The code may still be
running in the instance.

## Output

State the evidence, not just "connected":

- `connection_id` and target;
- PID, working directory, configuration root and entry;
- buffer, window and cursor;
- tool names that are actually available.

If a resource or tool is missing, say what could not be read and what remains
unverified.

## Limits

- `get_targets` only finds sockets created by the plugin; a manually started
  TCP listener must be reported by the user.
- The connection ID identifies a target string, not a project or a buffer.
- This skill does not prove that a client-side registration is valid; that is
  checked by the client's own configuration commands.
