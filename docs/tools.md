# MCP Tools Reference

The server provides the built-in tools listed below. Tools discovered
from Neovim Lua are described under [Dynamic tools](#dynamic-tools).

## Connection Management

- **`get_targets`**: Discover available Neovim targets
  - Returns list of discoverable Neovim socket paths created by the plugin
  - No parameters required

- **`connect`**: Connect via Unix socket/named pipe
  - Parameters: `target` (string) - Socket path from get_targets
  - Returns: `connection_id` (string) - Deterministic connection identifier

- **`connect_tcp`**: Connect via TCP
  - Parameters: `target` (string) - TCP address (e.g., "127.0.0.1:6666")
  - Returns: `connection_id` (string) - Deterministic connection identifier
  - **Note**: Unix socket paths are not accepted; use `connect` tool for Unix sockets

- **`disconnect`**: Disconnect from specific Neovim instance
  - Parameters: `connection_id` (string) - Connection identifier to disconnect

## Connection Error Handling

When using connection-aware tools, the following error conditions may occur:

### Stale Connection Detection

If a Neovim connection becomes stale (e.g., Neovim process terminated), the
server will:
1. Automatically detect the stale connection when attempting to use it
2. Remove the stale connection from the registry
3. Return a clear error message with `error_type: "stale_connection"` and
   `suggested_action: "reconnect"`

To recover from a stale connection:
```bash
# Use the connect tool to re-establish the connection
connect {"target": "/path/to/nvim.sock"}
```

### Connection Not Found

If an invalid or non-existent `connection_id` is provided, the server returns
an error indicating the connection was not found.

## Connection-Aware Tools

All tools below require a `connection_id` parameter from the connection
establishment phase:

### Navigation and Positioning

- **`navigate`**: Navigate to a specific position in the current buffer or open
  a file at a specific position
  - Parameters: `connection_id` (string), `document` (DocumentIdentifier),
    `line` (number), `character` (number) (all positions are 0-indexed)
  - Returns: Navigation result with `path` (string), `line` (number, 0-based),
    `column` (number, 0-based)

- **`cursor_position`**: Get the current cursor position: buffer name,
  and zero-based row/col index
  - Parameters: `connection_id` (string) - Target Neovim connection

### Buffer Operations

- **`list_buffers`**: List all open buffers with names and line counts
  - Parameters: `connection_id` (string) - Target Neovim connection

- **`read`**: Read document content with universal document identification
  - Parameters: `connection_id` (string), `document` (DocumentIdentifier),
    `start` (number, optional, default: 0) - Start line index (0-based),
    `end` (number, optional, default: -1) - End line index, exclusive
    (0-based, -1 for end of buffer)
  - Returns: Document content as text
  - Notes: Supports reading from buffer IDs, project-relative paths, and
    absolute file paths with optional line range specification

## Code Execution

- **`exec_lua`**: Execute Lua code in Neovim
  - Parameters: `connection_id` (string), `code` (string) - Lua code to execute
  - Optional: `format` (`debug` or `json`; default `debug`),
    `timeout_ms` (give up waiting after this many milliseconds)
  - Returns: `result`. `debug` keeps the existing text rendering of the RPC
    value; `json` returns the value as JSON and reports a conversion error
    for keys or binary values that JSON cannot represent
  - Errors: a timeout only means the caller stopped waiting; the code may
    still be running and is never retried automatically. The error payload
    carries `error_type` (`timeout`, `connection_lost`, `conversion_error`
    or `api_error`)

## Diagnostics

The `debug_*` tools show which configuration is in effect, why a plugin
misbehaves, and reproduce a failure in an isolated instance. They fall into
three classes:

- **Read-only probes** query a live instance and change nothing:
  `debug_get_environment`, `debug_get_messages`, `debug_inspect_keymap`,
  `debug_inspect_option`, `debug_inspect_autocmd`, `debug_inspect_command`,
  `debug_inspect_runtime`, `debug_inspect_plugin`, `debug_inspect_lsp`,
  `debug_inspect_treesitter`, `debug_inspect_highlight`.
- **Temporary observation** records what a live instance does for a limited
  time: `debug_trace` and `debug_snapshot`.
- **Runs configuration** executes a copy of a configuration in a Neovim
  instance owned by the server: `debug_sandbox`, `debug_reproduce_issue`,
  `debug_check_health`, `debug_profile`, `debug_bisect_plugins`. The working
  instance is not modified, but the copied configuration runs with the
  current user's permissions.

Every answer uses the same envelope:

- `target`: the connection or experiment the data came from
- `collected_at`: collection time (UTC)
- `data`: the records
- `warnings`: missing data, truncation and inferences
- `page`: `cursor`, `limit`, `returned`, `total`, `next_cursor` and
  `truncated_record`; `null` when the answer is not a list

Records carry `source` (`observed`, `inferred` or `unknown`) and the `basis`
(the API or script) they come from. Lists default to 50 records per page, at
most 200 records and 64 KiB; continue with `page.next_cursor`.

### Read-only probes

- **`debug_get_environment`**: Identify the target process
  - Parameters: `connection_id`
  - Returns: PID, version, configuration root and entry, launch arguments,
    working directory, window, buffer, cursor, mode and capabilities
  - Side effects: none

- **`debug_get_messages`**: Page through the message history, newest first
  - Parameters: `connection_id`, `limit`, `cursor`
  - Returns: message lines kept verbatim, without a guessed level
  - Side effects: none

- **`debug_inspect_keymap`**: Explain a mapping
  - Parameters: `connection_id`, `mode` (n, i, v, x, s, o, c, t), `lhs`
    (omit to list the mode), `buffer`, `window`, `limit`, `cursor`
  - Returns: the effective mapping, the global and buffer-local definitions
    with their registration and definition locations, and candidates in
    other buffers
  - Side effects: none; the current window is not switched

- **`debug_inspect_option`**: Explain an option
  - Parameters: `connection_id`, `name`, `buffer`, `window`
  - Returns: effective value, scope, global and local values, and where the
    value was last set
  - Side effects: none. A window and a buffer that do not belong together
    are refused

- **`debug_inspect_autocmd`**: List autocommands of an event
  - Parameters: `connection_id`, `event` (omit for all), `group`, `buffer`,
    `limit`, `cursor`
  - Returns: group, pattern, buffer scope and callback description
  - Side effects: none; callbacks are described, never run

- **`debug_inspect_command`**: Show a user command
  - Parameters: `connection_id`, `name`, `buffer`
  - Returns: global and buffer-local definitions; the buffer-local one is
    marked as effective
  - Side effects: none; the command is not executed

- **`debug_inspect_runtime`**: Show module candidates
  - Parameters: `connection_id`, `module`, `filter`, `limit`, `cursor`
  - Returns: runtimepath order, loaded scripts and, for a module, the file
    candidates on the runtimepath and whether it is cached
  - Side effects: none; the module is never required

- **`debug_inspect_plugin`**: Report plugin state
  - Parameters: `connection_id`, `name`, `filter`, `limit`, `cursor`
  - Returns: for lazy.nvim, install and load evidence, declared triggers,
    dependencies, dependents and recorded errors; without a supported
    manager, native directory information with an unknown load state
  - Side effects: none; no plugin is loaded

- **`debug_inspect_lsp`**: Explain language server state for a buffer
  - Parameters: `connection_id`, `buffer`, `log_tail` (omit for no log)
  - Returns: attached clients, configuration root, command availability,
    capabilities, diagnostics, formatter candidates and whether `definition`
    is available with its basis
  - Side effects: none; no client is started and nothing is formatted

- **`debug_inspect_treesitter`**: Explain parser state at a position
  - Parameters: `connection_id`, `buffer`, `row` (zero-based), `col`
    (zero-based byte column)
  - Returns: language, injections, parser availability, node and captures
  - Side effects: none; no parser is installed

- **`debug_inspect_highlight`**: Explain what highlights a position
  - Parameters: `connection_id`, `buffer`, `row`, `col` (byte column)
  - Returns: syntax groups, treesitter captures, semantic tokens, extmarks
    with namespace and priority, highlight definitions with links, per-window
    differences, and the final layer when one clearly wins
  - Side effects: none. Out-of-range positions are refused

### Temporary observation

- **`debug_trace`**: Record autocommand events for a limited time
  - Parameters: `connection_id`, `action` (`start`, `get`, `stop`, `clear`),
    `trace_id`, `events`, `buffer`, `user_pattern`, `duration_ms` (default
    30000, maximum 120000), `capacity` (default 500, maximum 2000), `after`,
    `limit`, `cursor`
  - Returns: the trace handle and ordered events with sequence number and
    time, plus the number of dropped events
  - Notes: records events that fired, never how often a registered callback
    ran. `stop` freezes the record; a trace expires on its own and removes
    its listeners. A handle stops working after the connection is replaced
    or disconnected

- **`debug_snapshot`**: Capture and compare configuration state
  - Parameters: `action` (`create`, `list`, `diff`, `delete`),
    `connection_id`, `snapshot_id`, `other_snapshot_id`, `sections`, `label`,
    `buffer`
  - Sections: `options`, `keymaps`, `commands`, `autocmds`, `plugins`,
    `modules`, `runtimepath`, `lsp`, `highlights`
  - Returns: snapshot metadata, or per-section `added`, `removed`,
    `changed` and `uncomparable` entries
  - Notes: snapshots live in session memory (15 minutes idle expiry,
    16 MiB per session) and stay comparable after the connection is gone.
    Entries are paired by file path, scope and identity; unnamed buffers
    and truncated sections are listed as `uncomparable` instead of as
    changes

### Isolated experiments

- **`debug_sandbox`**: Manage isolated Neovim instances and run steps
  - Parameters: `action` (`plan`, `create`, `list`, `destroy`, `run`,
    `compare`), `experiment_id`, `other_experiment_id`, `mode` (`clean`,
    `minimal`, `user_config`, `custom`, `bisect`), `config_path`,
    `plugin_dirs`, `files`, `plugins`, `label`, `confirm_trusted`, `steps`,
    `timeout_ms`
  - Returns: the plan with entry points and risks, the experiment handle,
    step results or the cleanup report
  - Notes: each instance gets a private directory, XDG directories and RPC
    socket, so it never appears in `get_targets`. `user_config`, `custom`
    and `bisect` run caller-supplied configuration and require
    `confirm_trusted: true`. Start-up waits at most 10 seconds. `destroy`
    asks the instance to quit, kills it if needed, then removes the private
    directory. The nvim-mcp plugin does not start its server inside an
    experiment

- **`debug_reproduce_issue`**: Replay steps and compare before and after
  - Parameters: `experiment_id`, `steps`, `snapshot_sections`, `timeout_ms`
  - Returns: step results with messages, the verdict, and the snapshot
    difference between before and after
  - Notes: the first step that fails, times out or errors ends the run

- **`debug_check_health`**: Run `:checkhealth` for one component
  - Parameters: `experiment_id` (or `mode` and `config_path`), `component`,
    `timeout_ms`
  - Returns: the report, with `status` `checked`, `component_missing` or
    `check_failed`
  - Notes: runs in a separate child process

- **`debug_profile`**: Measure start-up, callback and Lua cost
  - Parameters: `experiment_id`, `measures` (`startup`, `callbacks`, `lua`),
    `samples` (default 3, maximum 10), `steps`, `timeout_ms`
  - Returns: cold and warm start-up samples with median, per-event callback
    counts and times, Lua heap before and after, and what was not covered
  - Notes: only experiment instances are instrumented; a live instance is
    never wrapped

- **`debug_bisect_plugins`**: Narrow a stable failure to a plugin set
  - Parameters: `action` (`start`, `status`, `cancel`), `experiment_id`,
    `bisect_id`, `plugins`, `steps` (must contain an `assert`), `budget`
    (default 32), `timeout_ms`
  - Returns: a verified local minimum with single-plugin results and the
    trial log, or an explicit reason why the result is undecided
  - Notes: every trial runs in a fresh instance

#### Steps

`steps` is a list of objects with a `type`:

- `open`: open a file from the experiment's working directory (`path`)
- `lua`: run a Lua chunk; the first returned value is reported (`code`)
- `command`: run an Ex command (`command`)
- `trigger`: fire an autocommand event (`event`, `pattern`, `data`)
- `wait`: wait until a Lua expression is truthy (`condition`, `timeout_ms`)
- `query`: run a read-only probe (`probe`, `params`)
- `assert`: compare a probe result or a Lua expression (`query` or `lua`,
  `path`, `op`, `value`, `message`)

Assertion operators: `eq`, `ne`, `gt`, `ge`, `lt`, `le`, `contains`,
`truthy`, `falsy`, `exists`.

## Dynamic tools

Tools registered from Neovim Lua are listed next to the built-in tools. They
are scoped to one connection and always take `connection_id`. A dynamic tool
whose full name equals a built-in tool is refused at registration; rename
the extension. Dynamic tools are not part of this reference.
