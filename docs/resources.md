# MCP Resources

## Per-connection subscribable resources

When a connection is active, the server lists five JSON resources besides
`nvim-connections://`, `nvim-instances://` and `nvim-tools://`:

| URI | Content |
| --- | --- |
| `nvim-session://{connection_id}` | Versioned snapshot of the current buffer, window, cursor, mode, selection and diagnostic counts |
| `nvim-buffers://{connection_id}` | Buffer list with names, paths, loaded/modified flags, file types and changedtick |
| `nvim-diagnostics://{connection_id}` | Per-severity counts and up to 200 diagnostic items across buffers |
| `nvim-quickfix://{connection_id}` | Quickfix list ID, version, title, context, current index and up to 200 items |
| `nvim-selection://{connection_id}` | Active visual selection range, or an explicit inactive result that never uses historical marks |

Every resource supports `resources/read`. Clients that support resource
subscriptions can call `resources/subscribe` and `resources/unsubscribe` for
any of these URIs (`resources` capability advertises `subscribe: true`).
Notifications carry only the updated URI (`notifications/resources/updated`);
the client reads the resource again to obtain the new snapshot. Event bursts
are coalesced, and a slow client never blocks RPC calls. A subscribe emits no
initial notification. Repeating subscribe or unsubscribe is idempotent.

Publishing findings through `publish_findings` actively invalidates the
Quickfix resource; direct edits to Quickfix from other plugins are caught by a
low-frequency version check while subscribed. Subscriptions are scoped to one
MCP session and one connection generation. Unsubscribing stops only that
resource for that session, disconnecting or replacing a connection cancels
its tasks and target autocmds/timers, and an address reused by a new process
never inherits old subscriptions. Normal reads always work even when the
client or host does not support subscriptions.

`nvim-connections://`, `nvim-instances://`, `nvim-tools://` and
`nvim-tools://{connection_id}` remain readable and are not subscribable.

Access connection and buffer information through structured URI schemes:

## Available Resources

### Connection Monitoring

- **`nvim-connections://`**: List all active Neovim connections
  - Returns array of connection objects with `id` and `target` information
  - Useful for monitoring multiple concurrent Neovim instances

### Tool Registration Overview

- **`nvim-tools://`**: Overview of all tools and their connection mappings
  - Shows static tools (available to all connections) and dynamic tools
    (connection-specific)
  - Useful for understanding tool availability across connections

- **`nvim-tools://{connection_id}`**: List of tools available for a specific connection
  - Includes both static and connection-specific dynamic tools
  - Provides detailed view of tools available for a particular Neovim instance

## Usage Examples

### List Active Connections

```json
{
  "method": "resources/read",
  "params": {
    "uri": "nvim-connections://"
  }
}
```

### Get Tools Overview

```json
{
  "method": "resources/read",
  "params": {
    "uri": "nvim-tools://"
  }
}
```

Connection IDs are deterministic BLAKE3 hashes of the target string for
consistent identification across sessions.
