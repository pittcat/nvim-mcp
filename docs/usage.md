# Usage Guide

This guide covers detailed usage patterns, workflows, and transport modes for the
nvim-mcp server.

## Quick Start

### 1. Setup Neovim Integration

#### Option A: Using Neovim Plugin (Recommended)

With a plugin manager like `lazy.nvim`:

```lua
return {
    "linw1995/nvim-mcp",
    -- install the mcp server binary automatically
    -- build = "cargo install --path .",
    build = [[
      nix build .#nvim-mcp
      nix profile remove nvim-mcp
      nix profile install .#nvim-mcp
    ]],
    opts = {},
}
```

This plugin automatically creates a Unix-Socket/pipe for MCP connections.

#### Option B: Manual Setup

Start Neovim with TCP listening or creating Unix-Socket:

```bash
nvim --listen 127.0.0.1:6666

# Or creating Unix-Socket
nvim --listen ./nvim.sock
```

Or add to your Neovim config:

```lua
vim.fn.serverstart("127.0.0.1:6666")

-- Or creating Unix-Socket
vim.fn.serverstart("./nvim.sock")
```

#### Option C: Using Install Script (HTTP Daemon Mode)

For a persistent HTTP server that runs as a system service:

```bash
# Build from source and install as a system service
./install.sh

# Use an existing binary
./install.sh --binary ./target/release/nvim-mcp

# Custom HTTP port
./install.sh --port 9090

# Binary already in ~/.local/bin/, configure service only
./install.sh --skip-build
```

The install script will:
- Build the binary from source (or use provided binary)
- Install to `~/.local/bin/`
- Configure a system service (systemd on Linux, launchd on macOS)
- Start the HTTP server with auto-connect mode

After installation, configure your MCP client:

```bash
claude mcp add -s local nvim --transport http http://127.0.0.1:8080
```

### 2. Start the Server working with various clients

```bash
# Configure claude to auto-connect to current project Neovim instances (recommended)
claude mcp add -s local nvim -- nvim-mcp --log-file . \
  --log-level debug --connect auto

# Your full options to start the server
# Start as stdio MCP server (default, manual connection mode)
nvim-mcp

# Auto-connect to current project Neovim instances
nvim-mcp --connect auto

# Connect to specific target (TCP address or socket path)
nvim-mcp --connect 127.0.0.1:6666
nvim-mcp --connect /tmp/nvim.sock

# With custom logging
nvim-mcp --log-file ./nvim-mcp.log --log-level debug

# HTTP server mode with auto-connection
nvim-mcp --http-port 8080 --connect auto

# HTTP server mode with custom bind address
nvim-mcp --http-port 8080 --http-host 127.0.0.1
```

## Command Line Options

- `--connect <MODE>`: Connection mode (default: manual)
  - `manual`: Traditional workflow using get_targets and connect tools
  - `auto`: Automatically connect to all project-associated Neovim instances
  - Specific target: TCP address (e.g., `127.0.0.1:6666`) or absolute socket path
- `--log-file <PATH>`: Path to log file (defaults to stderr)
- `--log-level <LEVEL>`: Log level (trace, debug, info, warn, error;
  defaults to info)
- `--http-port <PORT>`: Enable HTTP server mode on the specified port
- `--http-host <HOST>`: HTTP server bind address (defaults to 127.0.0.1)
- `--allow-prompt-auto-dismiss`: Locally allow guarded automatic Enter for a
  confirmed hit-enter prompt. Disabled by default; `NVIM_MCP_PROMPT_AUTO_DISMISS=1`
  enables the same fixed server-side ceiling. Tool parameters can only narrow
  this permission and still need the target plugin's local grant and an
  explicit `interaction: "auto_dismiss"` request

## Bundled Agent Skills

The binary embeds nine agent skills and can list and install them offline.
Management subcommands print their result and exit; they never start the
server.

```bash
# List the nine skill names and their purposes
nvim-mcp skills list

# Install all entries into a Codex skills directory
nvim-mcp skills install --dir "$HOME/.agents/skills"

# Preview a single entry for Claude Code
nvim-mcp skills install nvim-debug --dir "$HOME/.claude/skills" --dry-run
```

Remove `--dry-run` to write. `--force` replaces only same-named regular files
of the selected skills and preserves extra files. Each entry is installed as
`DIR/<name>/SKILL.md` plus its references. The directory is required and may
be relative or absolute.

`nvim-mcp setup` (or `nvim-mcp setup --help`) prints the offline guide for
the Neovim plugin, Codex and Claude Code registration, connection verification
and troubleshooting. See [Offline Setup](skills/setup.md).

## Usage Workflows

Once both the MCP server and Neovim are running, here are the available workflows:

### Automatic Connection Mode (Recommended)

When using `--connect auto`, the server automatically discovers and connects to
Neovim instances associated with your current project:

1. **Start server with auto-connect**:

   ```bash
   nvim-mcp --connect auto
   ```

2. **Server automatically**:
   - Detects current project root (git repository or working directory)
   - Finds all Neovim instances for the current project
   - Establishes connections with deterministic `connection_id`s
   - Reports connection status and IDs
3. **Use connection-aware tools directly**:
   - Server logs will show the `connection_id`s for connected instances
   - Use tools like `list_buffers`, `read`, etc. with these IDs
   - Access resources immediately without manual connection setup

### Specific Target Mode

For direct connection to a known target:

1. **Connect to specific target**:

   ```bash
   # TCP connection
   nvim-mcp --connect 127.0.0.1:6666

   # Unix socket connection
   nvim-mcp --connect /tmp/nvim.sock
   ```

2. **Server automatically connects and reports the `connection_id`**
3. **Use connection-aware tools with the reported ID**

### Manual Connection Mode (Traditional)

For traditional discovery-based workflow:

1. **Discover available Neovim instances**:
   - Use `get_targets` tool to list available socket paths
2. **Connect to Neovim**:
   - Use `connect` tool with a socket path from step 1
   - Save the returned `connection_id` for subsequent operations
3. **Perform operations**:
   - Use tools like `list_buffers`, `read`, etc. with your `connection_id`
   - Access resources like `nvim-connections://` or `nvim-tools://`
4. **Optional cleanup**:
   - Use `disconnect` tool when completely done

## Monitored Lua execution and prompt recovery

Third-party plugin updates can change state and then wait at a Neovim
hit-enter prompt while the original RPC has not returned. Use the monitored
path instead of guessing from connection noise or retrying the update:

1. Preflight with `get_editor_state` to see the connection, probe, editor
   mode and optional window metadata separately. Do not start when a prompt
   already exists or the probe is unavailable.
2. Call `exec_lua` with a finite `timeout_ms` (1–600000) and
   `interaction: "observe"`. Omit `interaction` only for the legacy behavior.
   The first response returns within 2 seconds with `execution_id`,
   `revision`, `status` and the latest editor evidence. `format` defaults to
   `auto`: native JSON is returned when the value is representable, and the
   Debug text is kept with sibling `result_format: "debug"` and
   `fallback_reason` when conversion fails. Pass explicit `json` when a strict
   conversion error is required, or `debug` for the legacy text rendering.
   `interaction` belongs to `exec_lua`; `after_revision` and `wait_ms` belong
   to `execution_status`.
3. Continue the same call with `execution_status` using `after_revision` and
   `wait_ms` (maximum 30000). Waiting never extends the original deadline and
   never resubmits Lua. If the initial request was interrupted before you
   received the identifier, list active and recent executions with
   `execution_status` (omit `execution_id`, `action: "list"`).
4. After the prompt is handled by the user, the waiter returns the original
   `result` or `error`. A timeout or connection loss returns `result_unknown`:
   the Lua code may still run, so re-read the editor or plugin state before
   any further write. Never retry a timed-out write automatically. A Lua
   return is not proof that a plugin callback or background install finished;
   confirm with the plugin's own state or a bounded callback wait before
   reporting success.

Prompt recovery is off by default. Guarded automatic Enter needs all of:
the server started with `--allow-prompt-auto-dismiss` or
`NVIM_MCP_PROMPT_AUTO_DISMISS=1`; the target plugin configured locally, for
example `require("nvim-mcp.ui").configure_prompt_recovery({ auto_dismiss = true })`
or `require("nvim-mcp").setup({ prompt_recovery = { auto_dismiss = true } })`;
and the tool call requesting `interaction: "auto_dismiss"`. Without them the
response stays observation-only and reports the refusal reason
(`manual_required`, `server_grant_missing`, `plugin_grant_missing`,
`plugin_missing`, `prompt_changed`, `request_cancelled` and similar). Experiment
steps request the same capability with `auto_dismiss: true`, require an
exclusive persistent or terminal UI and reject recorded drafts. Pager,
confirmation, password, input, override, auth and selection prompts are never
answered automatically, and global message options are never changed.
See `skills/shared/interaction-state.md` for the full evidence and refusal
contract.

### Upgrading callers that relied on the old default

The default `exec_lua` result format changed from `debug` to `auto`:

- Callers that parse Debug text should pass `format: "debug"` explicitly.
- Callers that require strict JSON and expect `conversion_error` for
  unrepresentable values should pass `format: "json"`.
- Clients that send the same request to an older server should keep explicit
  `format: "json"` (or `"debug"`) in their built-in queries; `auto` is
  understood by this server only.
- `format: "auto"` (automatic result conversion) is unrelated to
  `interaction: "auto_dismiss"` (guarded prompt recovery).

The bundled skills now include symptom-scoped plugin-state guidance,
authorized repair handoff and asynchronous completion rules; reinstall them
with `nvim-mcp skills install` after upgrading.

## HTTP Server Transport

The server supports HTTP transport mode for web-based integrations and
applications that cannot use stdio transport. This is useful for web
applications, browser extensions, or other HTTP-based MCP clients.

> **Tip**: Use the [`install.sh`](#option-c-using-install-script-http-daemon-mode) script to automatically set up HTTP server as a system service.

### Starting HTTP Server Mode

```bash
# Start HTTP server on default localhost:8080
nvim-mcp --http-port 8080

# Bind to all interfaces
nvim-mcp --http-port 8080 --http-host 127.0.0.1

# With custom logging
nvim-mcp --http-port 8080 --log-file ./nvim-mcp.log --log-level debug
```

Important: `--http-port` only changes how `nvim-mcp` serves MCP after it starts. If your MCP client is still using a `command`/`args` child-process configuration, that client is still expecting `stdio` unless it has a separate HTTP URL transport configuration. Do not assume that adding `--http-port` to a `stdio` server entry automatically converts the client side to HTTP.

For Claude Code specifically:

```bash
# Stdio mode: Claude Code starts nvim-mcp as a subprocess
claude mcp add -s project nvim-mcp-stdio -- /Users/pittcat/Dev/Rust/nvim-mcp/target/release/nvim-mcp \
  --connect auto --log-file ./nvim-mcp.log --log-level debug

# HTTP mode: start nvim-mcp separately, then point Claude Code at the MCP endpoint
./target/release/nvim-mcp --http-port 8080 --http-host 127.0.0.1 --connect auto

# With explicit log file and debug logging
nvim-mcp --http-port 8080 --http-host 127.0.0.1 --connect auto --log-file ./nvim-mcp-http.log --log-level debug
claude mcp add -s project --transport http nvim-mcp-http http://127.0.0.1:8080
```

The `nvim-mcp-http` entry in `docs/nvim.json` does not start the HTTP server for you. Start the `nvim-mcp --http-port 8080 ...` process yourself first, then let Claude Code connect to `http://127.0.0.1:8080`.

For local Claude Code usage, prefer `--http-host 127.0.0.1` over `0.0.0.0`. On macOS, a different process bound to a more specific address such as `127.0.0.1:8080` can intercept localhost traffic even if `nvim-mcp` is also listening on `0.0.0.0:8080`.

### Multi-Client HTTP Mode (Shared Daemon)

The HTTP server supports multiple concurrent MCP clients sharing the same `nvim-mcp` daemon process. This enables scenarios like multiple Claude Code windows or other MCP clients connecting to a single long-running server.

#### Usage Pattern

> **Note**: You can use `install.sh` to automatically set up the HTTP server as a persistent system service. See [Option C](#option-c-using-install-script-http-daemon-mode) above.

```bash
# 1. Start the HTTP server (single daemon)
nvim-mcp --http-port 8080 --connect auto --log-file ./nvim-mcp.log --log-level info

# 2. Configure multiple clients to connect to the same MCP endpoint
# Client A (e.g., first Claude Code window)
claude mcp add -s project nvim-shared --transport http http://127.0.0.1:8080

# Client B (e.g., second Claude Code window)
claude mcp add -s project nvim-shared --transport http http://127.0.0.1:8080
```

#### Shared Connection Semantics

When using multi-client HTTP mode, the following semantics apply:

1. **Connection Visibility**: Neovim connections created by one client are visible to all clients sharing the same daemon. All clients can see and use the same `connection_id`s.

2. **Connection Persistence**: Connections persist across client sessions. If Client A creates a connection, Client B can use the same `connection_id` without reconnecting.

3. **Concurrent Requests**: Multiple clients can make requests concurrently without interfering with each other, even when accessing the same Neovim instance.

4. **Session Independence**: Each client maintains its own MCP session while sharing the underlying Neovim connection pool.

#### Configuration Tuning

The HTTP server is configured with settings optimized for multi-client scenarios:

- **Channel Capacity**: 64 concurrent requests (increased from default 16)
- **Keep-Alive**: Sessions remain active until explicitly closed (no timeout)

These settings ensure stable operation when multiple clients are active simultaneously.

#### Session Recovery

In multi-client HTTP mode, sessions may occasionally need to be recovered:

**Session Resume Behavior:**

- When resuming a session with an invalid or expired `mcp-session-id`, the
  server returns a 401 Unauthorized response instead of HTTP 500
- This is a recoverable error - clients should re-initialize their MCP session
- The error response includes clear messaging to guide recovery

**Recovery Steps:**

1. If you receive a session resume error, your client should re-initialize:
   - Re-send the `initialize` request to establish a new session
   - Re-discover and reconnect to Neovim instances as needed
2. Existing Neovim connections remain intact during session recovery
3. Other clients sharing the daemon are not affected

**Preventing Session Issues:**

- Use the server's default multi-client configuration (64 channel capacity,
  no keep-alive timeout)
- Avoid restarting the HTTP server while clients are active
- Monitor `debug_log.txt` for session-related warnings

#### Limitations and Best Practices

**Limitations:**

1. **Socket Lifecycle**: If a Neovim socket becomes stale (Neovim process terminates), the connection will fail gracefully with a clear error message, but other clients/sessions are not affected.

2. **No Built-in Authentication**: The HTTP server binds to localhost by default. Use `--http-host` with caution - only bind to external interfaces if you have appropriate network security in place.

3. **Client Disconnection**: When a client disconnects, other clients continue to function normally. However, consider using `--connect auto` so new clients automatically benefit from existing connections.

**Best Practices:**

1. **Use `--connect auto`**: When running as a shared daemon, auto-connection mode ensures all clients see the same pre-connected Neovim instances.

2. **Monitor Logs**: Enable appropriate logging to diagnose multi-client issues:
   ```bash
   nvim-mcp --http-port 8080 --connect auto --log-level debug
   ```

3. **Graceful Shutdown**: To stop the shared daemon, press `Ctrl+C` or send a termination signal. All sessions will be cleaned up properly.

4. **Connection Cleanup**: When done with a Neovim instance, use the `disconnect` tool to close the connection cleanly. This frees resources for all clients.

#### Troubleshooting

| Issue | Possible Cause | Solution |
|-------|---------------|----------|
| `Channel closed` errors | Session timeout or server overload | Ensure server uses default multi-client config; check logs for resource exhaustion |
| Connection not visible to other clients | Used `--connect manual` and client-specific connections | Use `--connect auto` for shared connections |
| Stale socket errors | Neovim process terminated | Restart Neovim and reconnect; stale socket errors are now handled gracefully |
| Port already in use | Another instance running | Kill existing process or use different port with `--http-port` |
| HTTP 401 Unauthorized on resume | Session expired or server restarted | Re-initialize MCP session; connections will need to be re-established |
| `connect_tcp` rejects path | Unix socket path passed to `connect_tcp` | Use `connect` tool for Unix sockets, `connect_tcp` for TCP addresses only |

## Remote Neovim over SSH

Run `nvim-mcp` on the SSH host that owns the editor; the local MCP client talks
only stdio to that remote process. The SSH host resolves all project paths,
sockets and sandbox directories, so local paths are never sent to a remote
server and a failed remote launch never falls back to a local instance.

### Preconfigure a fixed SSH host and launch command

Use an SSH alias in `~/.ssh/config` with host-key checking and non-interactive
authentication, for example:

```sshconfig
Host nvim-remote
    HostName devbox.example.internal
    User alice
    IdentityFile ~/.ssh/id_ed25519
    IdentitiesOnly yes
    StrictHostKeyChecking yes
    BatchMode yes
    ConnectTimeout 10
```

Install the same `nvim-mcp` binary, Neovim plugin and bundled Skills on the
remote host, then register a fixed command. Keep the command in the MCP
client configuration; do not build remote paths from model output or shell
interpolation.

```bash
# Codex
codex mcp add nvim-remote -- ssh -T -o BatchMode=yes nvim-remote \
  -- /home/alice/.local/bin/nvim-mcp --connect manual

# Claude Code
claude mcp add --transport stdio --scope local nvim-remote -- \
  ssh -T -o BatchMode=yes nvim-remote -- \
  /home/alice/.local/bin/nvim-mcp --connect manual
```

`--connect manual` is the safest remote default: after `initialize`, call
`get_targets`, `list_instances` and `resolve_instance` to choose the remote
instance by PID, remote working directory and buffer, then `connect` with the
returned remote socket. Do not use a local socket or local `--listen` path on
the remote server. When the remote project is fixed, a preconfigured wrapper
script or `Host` block may run `cd` to that fixed directory and use
`--connect auto`; never concatenate a model-generated project path into an
SSH remote command.

The remote Neovim plugin must be installed and `require("nvim-mcp").setup()`
loaded. A remote target without the plugin reports `plugin_missing`; an older
plugin reports `plugin_incompatible`. Resolve the remote installation instead
of injecting Lua or retrying against a local editor.

### Verify and troubleshoot the remote hop

Run these from the local machine before registering the client:

```bash
# 1. Non-interactive authentication and clean stdout (no banner pollution)
ssh -T -o BatchMode=yes nvim-remote -- true

# 2. Remote binary and version
ssh -T -o BatchMode=yes nvim-remote -- /home/alice/.local/bin/nvim-mcp --version

# 3. Remote project and plugin socket
ssh -T -o BatchMode=yes nvim-remote -- sh -c 'cd "$HOME/project" && ls -l /tmp/nvim-mcp.*.sock'
```

| Symptom | Meaning / action |
| --- | --- |
| `Host key verification failed` | Do not disable host checking. Verify the host fingerprint with the user, update `known_hosts`, then retry |
| `Permission denied (publickey)` | Fix the SSH agent/key or `User`/`IdentityFile`; never put credentials in examples or MCP config |
| SSH exits `127` / `not found` | Install the binary at the configured absolute path on the remote host; no local fallback is attempted |
| Non-JSON text before the MCP frame | A login shell banner polluted stdout. Use a silent non-interactive shell or fixed command; the MCP handshake fails diagnostically and must not be worked around by redirecting to a local server |
| `get_targets` returns several remote sockets | Compare remote PID, cwd and buffer with `inspect_instance`; ask the user if still ambiguous. Do not pick the first |
| `debug_session` reports `plugin_missing` | Install/enable the nvim-mcp plugin on the remote Neovim; do not answer consent locally |
| `debug_session` reports `plugin_incompatible` with a protocol-2 plugin | Update `lua/nvim-mcp` on the remote Neovim; protocol 2 cannot guarantee redacted error and range-pinned frame evidence, so the server refuses before reservation |
| Local stop runs while the MCP client is gone | The remote target starts its own retention timer and destroys the temporary capture queue by the read deadline; verify cleanup independently instead of assuming the dead client released it |
| SSH disconnects during a wait | The remote server exits and remote lease cleanup releases its owned collectors; on reconnect, re-run target discovery and request a new capture authorization rather than reusing any old session or handle |

### Remote live capture and replay

All `debug_session` confirmation prompts appear on the remote Neovim UI; the
local user does not see or approve them locally. Remote paths with spaces or
non-ASCII characters are resolved on the remote host, and `debug_sandbox` /
`debug_reproduce_issue` create and destroy their temporary files there, not
on the local filesystem. Authorized files and roots are canonicalized on the
remote host before breakpoint or variable binding; a symlink under an approved
root that points outside is rejected there, never reinterpreted locally.
Capture evidence keeps only redacted error metadata and bounded range-pinned
UI frames, and an expired or cleared capture draft is rejected on the remote
server before any replay step starts. Record the remote host alias, remote
version and cleanup receipt in the report; never describe a loopback SSH test
as proof of separate-host filesystem isolation.

## Diagnostics Workflows

The `debug_*` tools (see [Tools Reference](tools.md#diagnostics)) cover three
common investigations without writing Lua by hand.

### A key mapping does nothing

1. `debug_get_environment` confirms the target process and buffer.
2. `debug_inspect_keymap` with the mode and key shows the effective mapping
   and every global and buffer-local definition.
3. `debug_inspect_lsp` for the same buffer states whether a client is
   attached and whether it supports `definition`.

### A save runs something twice

1. `debug_inspect_autocmd` for `BufWritePre` lists the registrations.
2. `debug_trace` with `action: start` and `events: ["BufWritePre"]`, one
   save, then `action: get`: the trace shows how many events fired, not how
   many callbacks are registered.
3. To count callback invocations, create an experiment with `debug_sandbox`
   and run `debug_profile` with `measures: ["callbacks"]`.

### Two plugins only fail together

1. `debug_inspect_plugin` confirms that both plugins load.
2. `debug_sandbox` with `action: create`, `mode: bisect` and the plugin
   list, then `debug_bisect_plugins` with `action: start` and an `assert`
   step that describes the failure.
3. Poll with `action: status`: the result is a verified local minimum with
   the single-plugin results and the trial log, or an explicit reason why it
   is undecided.
