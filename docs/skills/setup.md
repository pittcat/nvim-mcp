# Offline setup guide

This guide is embedded in the `nvim-mcp` binary and is readable without the
source tree, the network, Python or a running Neovim. It covers installing the
bundled skills, enabling the Neovim plugin, registering an MCP client, and
proving that the client found the intended instance.

`nvim-mcp setup` prints this guide. `nvim-mcp --help` prints the shortest
path. `nvim-mcp skills install --help` explains file operations.

## 1. Install the skills

The binary contains all eight skills. Listing, previewing and installing do
not need the source tree or the network.

```bash
# List the eight entries and their purpose
nvim-mcp skills list

# Install everything for Codex
nvim-mcp skills install --dir "$HOME/.agents/skills"

# Preview one entry for Claude Code
nvim-mcp skills install nvim-debug --dir "$HOME/.claude/skills" --dry-run
```

Remove `--dry-run` to write. Each entry is installed as
`DIR/<name>/SKILL.md` plus its `references/`. Omit the names to install all
eight.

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

For an HTTP server instead of stdio:

```bash
nvim-mcp --http-port 8080 --connect auto
claude mcp add -s local --transport http nvim http://127.0.0.1:8080
```

## 4. Verify the connection

A successful registration does not prove that Neovim is connected. Check each
layer in order:

1. Registration exists: `codex mcp list` or `claude mcp list`.
2. The server is running: the client starts it from the registered command.
3. **Connections are visible.** Ask the agent to read `nvim-connections://`.
   When that resource is unavailable, call `get_targets`. An empty result can
   also come from `manual` mode or from no live socket, so treat it as "not
   verified", not as success.
4. **Connect only when nothing is listed.** Call `connect` with a socket from
   `get_targets`, or `connect_tcp` with an address such as `127.0.0.1:6666`.
   Keep the returned `connection_id`; every later call needs it.
5. **Prove the instance.** Call `debug_get_environment` with that
   `connection_id` and compare the working directory, configuration root, PID
   and current buffer with the project the user named. Ask the user when the
   evidence is ambiguous; do not use the first connection by default.
6. **Read on demand.** Call `cursor_position` and then `read` with the same
   `connection_id`:

   ```json
   {"connection_id": "abc123", "document": {"buffer_id": 3}, "start": 0, "end": 40}
   ```

   `start` is 0-based and inclusive; `end` is 0-based and exclusive; `-1`
   means end of buffer. The `buffer_id` comes from `cursor_position` or
   `list_buffers`, not from the example. Reading by buffer ID includes unsaved
   changes.
7. **Check the unsaved flag.** The `buffer.modified` field from
   `debug_get_environment` (or `list_buffers`) tells whether the content you
   quoted is saved. Report that flag with the range.

An empty connection list means no live target was found. Check that Neovim
runs in the project and that the plugin called `setup`, then repeat steps 3
to 6.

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
| Connection list is empty | Neovim running, plugin `setup`, `get_targets` |
| Several instances, wrong one used | `debug_get_environment` PID, cwd, buffer |
| Stale connection error | Re-run `get_targets`, connect, re-verify |
| Jump or diagnostics missing | `nvim-lsp-debug` and `debug_inspect_lsp` |
| Plugin loaded from the wrong path | `debug_inspect_runtime`, `debug_inspect_plugin` |
| Skills not discovered | The directory the client actually reads |
| Install reports a conflict | Preview, then `--force` for the selected skill |

The agent-facing skills contain the detailed workflows. Start with `nvim-mcp`
for connections, `nvim-context` for buffer content and `nvim-debug` for editor
behavior.
