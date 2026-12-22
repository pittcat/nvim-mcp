# Neovim MCP Server

[![codecov](https://codecov.io/gh/linw1995/nvim-mcp/graph/badge.svg?token=OFWOKQQFSD)](https://codecov.io/gh/linw1995/nvim-mcp)
![GitHub Actions Workflow Status](https://img.shields.io/github/actions/workflow/status/linw1995/nvim-mcp/CI.yaml)

A Model Context Protocol (MCP) server that provides seamless integration with
Neovim instances, enabling AI assistants to interact with your editor through
connections and access buffer and connection information via structured resources.
Supports both stdio and HTTP server transport modes for different integration
scenarios.


## UI automation and terminal evidence

- One batch `debug_sandbox` `action: "run"` replays keys, waits, assertions,
  diffs and resizes across Persistent UI, PTY and real Kitty backends. The run
  stops at the first failing step and reports `failed_index`.
- `screen_wait` supports text present/absent, change, next refresh and idle
  conditions with bounded deadlines; `pattern` matches per line inside a
  screen or zero-based right-open `region`. `screen_assert` covers whole
  screen, lines, cells, `text_at` literal display columns, cursors, regions and
  current-page floating windows. Failure evidence comes from the same frame
  (`frame_id`, `backend`, `step`, `position`, `expected`, `actual`,
  `elapsed_ms`, bounded `excerpt` up to 5 lines / 4 KiB).
- Within one run, `step:N` references name frames produced by completed steps
  (forward, non-frame and cross-batch references are rejected). Explicit
  `frame_id` references remain immutable; history is bounded to 32 frames and
  16 MiB with explicit eviction errors.
- Persistent grid, PTY VT screen and Kitty visible-text backends publish frames
  into the same history. Capability declarations report `refresh_basis`
  (`flush`, `parsed_output` or `observable_change`), cursor availability and
  unsupported terminal operations (float geometry, mode, missing cursor).
- `debug_sandbox`, `debug_reproduce_issue` and `debug_ui` return
  `structuredContent` from the same envelope object as the JSON text block and
  declare `outputSchema`; old text-only clients keep working and `read_image`
  preserves the JSON metadata then image block order.
- Screen resources `nvim://sandbox/{id}/screen` and
  `nvim://sandbox/{id}/frames/{frame_id}` are read-only, session-isolated and
  do not renew TTL; only current-session managed experiments are listed.
  Subscribe only to `.../screen`; notifications coalesce and re-reading gives
  the authoritative snapshot. Fixed frames stay immutable; truncation returns
  `frame_id` and `next_cursor` for fixed-frame pagination.
- Authorized live UI access via `debug_ui` with local `nvim-mcp.ui` consent,
  scoped observe/input permissions, finite TTL, revocation and cleanup that
  preserves the working instance.
- Health summaries (`debug_check_health` with `summary: true`) distinguishing
  missing components, collection failures, partial failure and real errors.
- Managed PTY and dedicated Kitty terminal experiments with independent
  observe/input/resize/recover paths, deterministic PTY PNG rendering with
  glyph coverage reporting, session-scoped native window capture and bounded
  image artifacts.

Example batch interaction (see each skill's `references/ui-automation.md`):

```json
{
  "action": "run",
  "experiment_id": "exp-0001",
  "steps": [
    {"type": "keys", "keys": "ihello<Esc>"},
    {"type": "screen_wait", "condition": "text_present", "text": "hello", "timeout_ms": 2000},
    {"type": "screen_assert", "frame_id": "step:1", "line": 0, "col": 0, "text_at": "hello"}
  ]
}
```

## Theme development and color inspection

- `theme_inspect_cursor` resolves the active cursor in one read-only call:
  theme name, current window/buffer, character and word, buffer and screen
  coordinates, highlight layers and link-resolved definitions.
- `theme_get_highlight` batch-resolves group definitions, links and display
  colors; `theme_get_palette` deduplicates the global highlight table by color
  and usage with direct groups, real link aliases, separate terminal indices
  and continuations bound to parameters, generation and definition digest.
- `theme_inspect_region` counts foreground/background colors per page (at
  most 512 codepoints) and merges adjacent attribute ranges.
- `theme_get_screen` reads fixed persistent sandbox frames with per-line runs,
  page attribute dictionaries, grid defaults and cursor coordinates without
  renewing the lease; existing text resources stay unchanged.
- `theme_check_contrast` evaluates explicit sRGB pairs with WCAG 2.2 relative
  luminance and unrounded contrast ratios.
- The `nvim-theme-dev` skill (bundled with the other built-in skills) covers
  cursor tracing, palette exploration, sandbox visual verification and
  contrast checks.

## Live capture and Lua runtime debugging

- `debug_session` records consent-gated, bounded live evidence from one
  working Neovim instance: events, error messages, approved normal-mode
  shortcut actions, local/Agent markers and, when explicitly requested, UI
  frames. The target confirms the listed scopes through the local plugin
  prompt; one capture owner is enforced, stop/revoke/expiry/disconnect release
  the target and produce auditable cleanup.
- P1 adds scoped Lua runtime evidence when the server and target plugin
  advertise it: call tracing for authorized files/roots with actual source
  identity, hook-conflict/replacement and JIT-flush reporting; non-blocking
  line breakpoint snapshots with frozen local/upvalue copies, bounded hits
  and no editor pause.
- `debug_session` `action: "draft"` turns reviewable captured evidence into
  bounded replay steps and explicit gaps. `debug_reproduce_issue` executes a
  confirmed draft only in an isolated experiment after checking the draft hash
  and current plan trust digest; gaps, changed steps, config drift and missing
  confirmation are refused before execution. The same draft can prove old
  failure, fixed pass and reverted failure with a passing normal control.
- Remote hosts use a preconfigured fixed SSH stdio launch command: the MCP
  server and every path/sandbox run on the remote host, host-key checking is
  never disabled, and failures never fall back to a local instance.
- Ten bundled Skills document the live-capture, runtime-debug and remote
  workflows; install them offline with `nvim-mcp skills install --dir ...`.
  Explicit interactive DAP pause/multi-language debugging remain P2 scope.

## Features

- **Multi-Connection Support**: Manage multiple concurrent Neovim instances
  with per-instance identity, PID and workspace attribution
- **Instance Discovery**: Find instances with or without the plugin, through
  native sockets, `$NVIM` or an explicit address; inspect and resolve the
  intended one before acting
- **Session Isolation**: Each HTTP session has its own connections, tools and
  traces; a replaced instance is reported instead of inherited
- **Guarded Execution**: `navigate` and `read` accept an `expected` buffer,
  path and `changedtick`, and return `context_changed` instead of acting on a
  moved editor
- **Universal Document Identifier**: Work with files by buffer ID, relative path,
  or absolute path
- **MCP Resources and Subscriptions**: Per-connection session, buffer, diagnostic,
  Quickfix and selection resources with stdio/HTTP subscriptions, coalesced
  updates and session/generation isolation
- **Agent Collaboration**: Focus-preserving navigation, compact context
  snapshots, Quickfix review publishing, opt-in review marks, and standalone
  `open`/`hook` commands for external edit sync
- **Multi-Transport Support**: Both stdio and HTTP server transport modes
- **Dynamic Tool System** ⚠️ **(Experimental)**: User-extensible custom tools
- **Plugin Integration**: Automatic setup through Neovim plugin
- **Config & Plugin Diagnostics**: Read-only probes, isolated sandbox
  experiments with host data fidelity, controlled reload, test-suite runner
  and input/observable assertions

## Installation

### Use Cargo install from crates.io

```bash
cargo install nvim-mcp
```

### Using Nix

```bash
nix profile install github:linw1995/nvim-mcp#nvim-mcp
```

### From Source

```bash
git clone https://github.com/linw1995/nvim-mcp.git && cd nvim-mcp
cargo install --path .
```

## Usage Cases Collection

<!-- markdownlint-configure-file
{
  "no-inline-html": false
}
-->

<video
  src="https://github.com/user-attachments/assets/6946ee1c-42ac-4313-ae10-ca92a4dd0ab7"
  style="max-height:640px; min-height: 200px">
</video>

- Diagnostic Analysis and Code Fixes (From [#10](https://github.com/linw1995/nvim-mcp/discussions/10))
- Smart Context Retrieval (From [#86](https://github.com/linw1995/nvim-mcp/discussions/86))
- And more in [Discussions](https://github.com/linw1995/nvim-mcp/discussions)

## Quick Start

### 1. Setup Neovim Integration

With a plugin manager like `lazy.nvim`:

```lua
return {
    "linw1995/nvim-mcp",
    build = "cargo install --path .",
    opts = {},
}
```

### 2. Configure `claude` or other MCP clients

```bash
# Auto-connect to current project Neovim instances (recommended)
claude mcp add -s local nvim -- nvim-mcp --log-file . \
  --log-level debug --connect auto

# List active connections
claude "list @nvim-connections://"
```

To inspect instances before connecting, use the CLI without starting the MCP
server:

```bash
nvim-mcp instances list --json
nvim-mcp instances resolve --project . --json
nvim-mcp instances watch --json
```

The plugin is optional for discovery: native sockets, `$NVIM` and explicit
`--listen` addresses are also supported. Sandbox instances and anything marked
`NVIM_MCP_DISABLE` are excluded.

### 3. Install the agent skills (optional)

The binary ships ten agent skills and installs them without the source tree
or the network:

```bash
# List the ten entries and their purpose
nvim-mcp skills list

# Install everything for Codex
nvim-mcp skills install --dir "$HOME/.agents/skills"

# Preview one entry for Claude Code
nvim-mcp skills install nvim-debug --dir "$HOME/.claude/skills" --dry-run
```

Remove `--dry-run` to write. The [Offline setup guide](docs/skills/setup.md)
covers the Neovim plugin, Codex and Claude Code registration, connection
verification and troubleshooting. The `nvim-plugin-dev` skill installs with
its exploration/testing references and portable regression templates; it does
not bundle `mini.test` itself, so the target project provides that dependency
locally (the templates support an offline `NVIM_PLUGIN_DEPS` list).

## Upgrade notes

- **HTTP sessions are isolated.** A new session no longer inherits another
  session's manual connections, tools or traces. A startup target captured at
  launch is reconnected only after its identity is verified; an address reused
  by a different process is refused.
- **Discovery no longer deletes stale files.** A socket that fails its probe
  is kept for inspection and only reported as unresponsive; a confirmed-dead
  instance is removed from the result, not from disk. Explicit connections and
  the plugin socket path keep working as before.
- **Stale IDs require a new selection.** A connection ID from a previous
  session, or from a replaced generation, returns `stale_connection` instead
  of silently reconnecting.
- **Avoiding discovery or recovery.** Run with `--connect manual` and connect
  an explicit socket or TCP address to bypass auto-connect and automatic
  recovery; recovery then requires an explicit `reconnect`. Native discovery
  only runs when you call `list_instances`/`resolve_instance` or the
  `instances` CLI.

## Documentation

For detailed information, see:

- **[Usage Guide](docs/usage.md)**: Detailed usage workflows, CLI options,
  and transport modes
- **[Tools Reference](docs/tools.md)**: Complete reference for the built-in MCP tools
- **[Resources](docs/resources.md)**: MCP resources and URI schemes
- **[Offline Setup](docs/skills/setup.md)**: Skill installation, client
  registration and connection verification
- **[Development](docs/development.md)**: Development setup, testing,
  and contributing

## Development

Basic development setup:

```bash
# Enter development shell
nix develop .

# Run tests
cargo test -- --show-output

# Build and run
cargo run -- --connect auto
```

See [Development Guide](docs/development.md) for complete setup instructions,
testing procedures, and contribution guidelines.
