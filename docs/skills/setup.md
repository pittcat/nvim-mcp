# Offline setup guide

This guide is embedded in the `nvim-mcp` binary and is readable without the
source tree, the network, Python or a running Neovim. It covers installing the
bundled skills, enabling the Neovim plugin, registering an MCP client, and
proving that the client found the intended instance.

`nvim-mcp setup` prints this guide. `nvim-mcp --help` prints the shortest
path. `nvim-mcp skills install --help` explains file operations.

## 1. Install the skills

The binary contains all nine skills. Listing, previewing and installing do
not need the source tree or the network.

```bash
# List the nine entries and their purpose
nvim-mcp skills list

# Install everything for Codex
nvim-mcp skills install --dir "$HOME/.agents/skills"

# Preview one entry for Claude Code
nvim-mcp skills install nvim-debug --dir "$HOME/.claude/skills" --dry-run
```

Remove `--dry-run` to write. Each entry is installed as
`DIR/<name>/SKILL.md` plus its `references/` (and `templates/` for
`nvim-plugin-dev`). Omit the names to install all nine. Installing
`nvim-plugin-dev` alone provides the main guide, five references
(`connection-safety.md`, `exploration.md`, `ui-testing.md`, `mini-test.md`,
`regression.md`) and three regression templates (`minimal_init.lua`,
`test_plugin.lua`, `test_ui.lua`). All of it is embedded in the binary and
needs neither the source tree nor Neovim.

The skill is documentation plus templates. It does not bundle mini.test or
any Neovim plugin dependency: the target project must provide `mini.test`
(for example from a local mini.nvim checkout on `runtimepath`). The standalone
test entry documents the offline convention with `NVIM_PLUGIN_DEPS`: pass a
comma-separated list of local dependency directories (no download step), or
add the dependency to the project's own test entry. When mini.test is not
installed in an experiment, `debug_run_tests` reports `runner_missing`
instead of zero passing tests.

Rules:

- `--dir` is required and may be relative or absolute.
- A preview writes nothing, even when it reports conflicts.
- A file with different content blocks the whole batch unless `--force` is
  given. `--force` replaces only same-named regular files inside the selected
  skills and preserves every extra file.
- Identical files are skipped. The report lists create, replace, skip and
  conflict per path.

A custom directory works, but the client must be able to discover it:

```bash
nvim-mcp skills install nvim-debug --dir "./my skills"
```

Check the Codex and Claude Code skill discovery rules for the directories they
read. The install command never edits client configuration.

## 2. Enable the Neovim plugin

With `lazy.nvim`, when the binary is not installed yet:

```lua
return {
    "linw1995/nvim-mcp",
    build = "cargo install --path .",
    opts = {},
}
```

When `nvim-mcp` is already on `PATH`, avoid a second build:

```lua
return {
    "linw1995/nvim-mcp",
    build = false,
    opts = {},
}
```

Confirm the client can find the program before relying on `build = false`:

```bash
command -v nvim-mcp
nvim-mcp --version
```

The plugin entry point is `lua/nvim-mcp/init.lua`; `require("nvim-mcp")`
exposes `setup(opts)`. `setup` starts an RPC server on a project-derived path
such as `/tmp/nvim-mcp.<escaped-project-root>.<pid>.sock`, which is what
`get_targets` finds.

Without a plugin manager, start a listening instance manually:

```bash
nvim --listen 127.0.0.1:6666
```

The plugin is not required to be found. Without it the server enumerates
native Neovim sockets under the trusted per-user run directory, honours
`$NVIM` and accepts explicit `--listen` addresses. Instances started by the
server's own sandboxes and anything marked `NVIM_MCP_DISABLE` are excluded.
A native socket carries no project name, so its workspace is probed before it
is offered as a candidate.

## 3. Register the MCP client

stdio is the primary transport. The program prints these commands but never
runs them.

| Client | Command |
| --- | --- |
| Codex | `codex mcp add nvim -- nvim-mcp --connect auto` |
| Claude Code | `claude mcp add --transport stdio --scope local nvim -- nvim-mcp --connect auto` |

`--connect auto` attaches to every plugin socket of the current project.
Without it the server starts in `manual` mode, and the client connects with
`get_targets` and `connect`. A specific target skips discovery:

```bash
nvim-mcp --connect 127.0.0.1:6666
nvim-mcp --connect /tmp/nvim.sock
```

Discovery and selection are also available from the CLI without starting the
MCP server:

```bash
nvim-mcp instances list --json
nvim-mcp instances inspect --all --json
nvim-mcp instances status --json
nvim-mcp instances resolve --project . --json
nvim-mcp instances watch --json
```

The CLI prints the same process set as the MCP tools. `watch` prints a snapshot
first, then one event per line for added, removed, changed-context and
recovered instances.

For an HTTP server instead of stdio:

```bash
nvim-mcp --http-port 8080 --connect auto
claude mcp add -s local --transport http nvim http://127.0.0.1:8080
```

Each HTTP session has its own connection table. Two sessions may point at the
same or different instances; a manual binding made in one session is not
inherited by another, and an expired session must be initialized again.

## Remote project over SSH

When Neovim runs on another machine, install the same binary and plugin there
and register a fixed SSH stdio command in the local MCP client. The local
client starts `ssh`, and the remote host starts `nvim-mcp`; all paths, sockets
and sandboxes resolve on the remote host. Never send local socket paths or
fall back to a local server when the remote command fails.

```bash
# Remote installation checks (run from the local machine)
ssh -T -o BatchMode=yes nvim-remote -- /home/alice/.local/bin/nvim-mcp --version
ssh -T -o BatchMode=yes nvim-remote -- true   # stdout must be empty

# Codex registration with a fixed remote command
codex mcp add nvim-remote -- ssh -T -o BatchMode=yes nvim-remote \
  -- /home/alice/.local/bin/nvim-mcp --connect manual
```

Use `--connect manual` and select the remote target through `get_targets`,
`list_instances`, `resolve_instance` and `connect`; confirm remote PID, remote
working directory and buffer. An unknown host key, authentication failure,
missing remote binary, stdout banner, ambiguous remote target, missing plugin
or dropped SSH connection must be reported as a distinct failure, not repaired
by connecting to a local editor. For a fixed remote project, use a
preconfigured wrapper script or `Host` block instead of interpolating a
model-generated path into a shell command. See `docs/usage.md` for
troubleshooting and cleanup expectations.

## 4. Verify the connection

A successful registration does not prove that Neovim is connected. Check each
layer in order:

1. Registration exists: `codex mcp list` or `claude mcp list`.
2. The server is running: the client starts it from the registered command.
3. **Instances are visible.** Read `nvim-instances://`, or call
   `list_instances`. A live instance reports PID, project root and address;
   an unresponsive one is kept and marked while a confirmed-dead one is
   dropped. When the resource is unavailable, call `get_targets`. An empty
   result can also come from `manual` mode or from no live socket, so treat
   it as "not verified", not as success.
4. **Select an instance.** Call `resolve_instance` when the project is known,
   and `inspect_instance` to compare candidates. Ambiguity is answered with
   the candidate list, not with an arbitrary pick. `connection_status` reports
   the current binding and its generation.
5. **Connect only when nothing is listed.** Call `connect` with a socket from
   `get_targets`, or `connect_tcp` with an address such as `127.0.0.1:6666`,
   optionally with the expected identity. Keep the returned `connection_id`;
   every later call needs it. A replaced or stale ID returns
   `stale_connection` with a recovery hint; select again instead of reusing it.
6. **Prove the instance.** Call `debug_get_environment` with that
   `connection_id` and compare the working directory, configuration root, PID
   and current buffer with the project the user named. Ask the user when the
   evidence is ambiguous; do not use the first connection by default.
7. **Read on demand.** Call `cursor_position` and then `read` with the same
   `connection_id`:

   ```json
   {"connection_id": "abc123", "document": {"buffer_id": 3}, "start": 0, "end": 40}
   ```

   `start` is 0-based and inclusive; `end` is 0-based and exclusive; `-1`
   means end of buffer. The `buffer_id` comes from `cursor_position` or
   `list_buffers`, not from the example. Reading by buffer ID includes unsaved
   changes.
8. **Guard the context.** When an operation depends on the current file, pass
   `expected` with `buffer_id`, `path` and optionally `changedtick` from the
   evidence you just read. A mismatch returns `context_changed` with a
   `suggested_action` of `re-read`; re-read and retry instead of forcing the
   operation. A write that times out reports an unknown result and must not
   be re-sent.
9. **Check the unsaved flag.** The `buffer.modified` field from
   `debug_get_environment` (or `list_buffers`) tells whether the content you
   quoted is saved. Report that flag with the range.

An empty connection list means no live target was found. Check that Neovim
runs in the project and that the plugin called `setup`, then repeat steps 3
to 8. Without the plugin, confirm the native socket exists and that the
server is allowed to read the run directory.

## Optional external edit hooks

External edit sync is disabled by default. Enabling it means registering one
command hook per client so a successful write event can refresh clean
buffers in the already-open Neovim instance. The program never edits client
configuration.

Configure the user's project root explicitly in the command. The hook reads
the client event from standard input and prints a JSON report; it never takes
the instance address from the event.

Claude Code (PostToolUse for Edit and Write):

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "Edit|Write",
        "hooks": [
          {
            "type": "command",
            "command": "nvim-mcp hook --project \"$CLAUDE_PROJECT_DIR\""
          }
        ]
      }
    ]
  }
}
```

Codex (PostToolUse for apply_patch):

```json
{
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "apply_patch",
        "hooks": [
          {
            "type": "command",
            "command": "nvim-mcp hook --project \"$PWD\""
          }
        ]
      }
    ]
  }
}
```

Use the client's documented hook file for the JSON above and replace the
project variable with the user's actual project root. Run a clean saved file
edit and confirm the report contains `"status": "completed"` and a per-file
`"status": "refreshed"`; an unopened file reports `not_loaded`, a modified
buffer reports `conflict` and keeps its unsaved text, and ambiguous or missing
instances are skipped. Hook execution is deadline-bounded (`--timeout-ms`) and
reports `timeout` without blocking the host. Add `--marks` to the hook command
only when the user wants review marks for verified diffs; marks are visual
annotations only, default off, and can be listed, jumped or cleared through
`review_marks` (`clear` with a batch ID, or `all: true` for full cleanup).
Saving a buffer clears its modification marks; review findings clear by
batch. Remove the hook entry to disable automatic sync. The manual fallback
works without any hook:

```bash
nvim-mcp open --project "$PWD" src/main.rs
```

It shows the file with the focus-preserving navigation mode and returns
non-zero when no unique instance can be selected.

## Context, navigation and subscriptions

The bundled skills choose capabilities from the live tool schema and resource
list:

- `navigate` with `mode: "show"` reuses a code window or opens a split without
  stealing input focus; older servers report the location as text instead.
- `get_context` returns a versioned snapshot of buffer, cursor, active
  selection, diagnostic counts and semantic scope in one call, with optional
  bounded live text.
- `get_quickfix`, `get_location_list` and `publish_findings` read and publish
  review lists; publishing replaces the current list, keeps history and opens
  no window. If `publish_findings` is unavailable, findings stay copyable
  text rather than Lua writes.
- `review_marks` lists, jumps and clears opt-in marks created by
  `publish_findings` or `nvim-mcp hook --marks`. Saving clears modification
  marks; review marks clear by batch.
- `nvim-session://{connection_id}` and the other four per-connection
  resources are readable on demand and subscribable when the host supports
  MCP resource subscriptions. Notifications carry only the URI; clients
  re-read the resource.

## Read-only diagnosis and tool groups

`diagnose` is a read-only entry for keymap, option, command, plugin, autocmd
and lsp questions. It returns stable evidence IDs, a bounded `summary`
(<=4096 bytes), `normal`/`full` evidence views, `expand` and `page`, and
`since_revision` diffs. `context_changed` or `revision_invalidated` requires a
full re-read; permission denial stops the workflow.

Start the server with `--tool-group diagnostics` to advertise only discovery,
connection, status, `diagnose`, the six topic probes and runtime inspection.
Other tools are hidden from `tools/list` and direct calls return
`tool_group_denied`; the default full tool set is unchanged.

## 5. Two transport hops

Keep the two hops apart:

- **Client to MCP server:** stdio by default, or the streamable HTTP endpoint
  enabled by `--http-port`.
- **MCP server to Neovim:** a Unix socket or named pipe from the plugin, or a
  TCP address started with `--listen`.

A failure on one hop does not imply a failure on the other. An HTTP client can
be registered while its server cannot reach any Neovim socket.

## 6. Troubleshooting

| Symptom | Check |
| --- | --- |
| Client lists no server | The registered command path; `nvim-mcp --version` |
| Connection list is empty | Neovim running, plugin `setup` or a native socket; `list_instances` |
| Several instances, wrong one used | `inspect_instance` PID/cwd/buffer, then `resolve_instance` |
| Same project opened twice | Compare PID and `connection_status`; do not merge evidence |
| Stale connection error | Select again with `resolve_instance`, then connect |
| `context_changed` on navigate/read | Re-read the buffer and retry with fresh `expected` |
| Second HTTP session sees a stale target | Re-initialize the session; bindings are per session |
| Jump or diagnostics missing | `nvim-lsp-debug`, `diagnose` (lsp) or `debug_inspect_lsp` |
| Plugin loaded from the wrong path | `debug_inspect_runtime`, `debug_inspect_plugin` |
| Skills not discovered | The directory the client actually reads |
| Install reports a conflict | Preview, then `--force` for the selected skill |

The agent-facing skills contain the detailed workflows. Start with `nvim-mcp`
for connections, `nvim-context` for buffer content and `nvim-debug` for editor
behavior.
