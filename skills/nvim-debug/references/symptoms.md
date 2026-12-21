# Symptom to probe map

Start with `debug_get_messages` when the symptom includes an error. Then use
the narrowest probe below. Prefer `diagnose` for keymap, option, command,
plugin, autocmd and lsp: sample with `detail: "summary"` (at most 4 KiB),
expand an evidence ID or page `detail: "full"`, and diff with
`since_revision`. Status is `explained`, `healthy`, `partial` or `unknown`;
`unknown` gaps are evidence, not guesses. If `revision_invalidated` or
`context_changed` is returned, re-read the full snapshot instead of reusing
old evidence. When the server has no `diagnose` (older version), use the old
probes below. A permission denial stops the workflow; do not bypass it.

## Keys

| Observation | Probe | Parameters to check |
| --- | --- | --- |
| Key does nothing | `debug_inspect_keymap` | `mode`, `lhs`, `buffer`, `window` |
| Global mapping wins over a buffer mapping | `debug_inspect_keymap` | same; compare candidates |
| Mapping exists in another buffer | `debug_inspect_keymap` | omit `buffer` to see candidates |
| Mapping registered by a plugin | `debug_inspect_keymap` | read the registration and definition locations |

`lhs` is the left-hand side as Neovim stores it, including `<leader>` once
expanded. The probe does not switch the current window.

## Options

| Observation | Probe | Parameters to check |
| --- | --- | --- |
| Unexpected value | `debug_inspect_option` | `name`, `buffer`, `window` |
| Global and local values differ | `debug_inspect_option` | check scope and local value |
| Last writer unknown | `debug_inspect_option` | read where the value was last set |

## Commands and autocommands

| Observation | Probe | Parameters to check |
| --- | --- | --- |
| User command missing | `debug_inspect_command` | `name`, `buffer` |
| Buffer-local command shadows a global one | `debug_inspect_command` | check the effective marker |
| Autocommand does not fire | `debug_inspect_autocmd` | `event`, `group`, `buffer` |
| Need to know whether an event fires | `debug_trace` | smallest `events` list, `duration_ms` |

`debug_inspect_autocmd` describes callbacks; it never runs them. `diagnose`
`topic: "autocmd"` adds simple pattern/buffer match results and marks complex
patterns unknown; it still does not prove execution.

## Loading and plugins

| Observation | Probe | Parameters to check |
| --- | --- | --- |
| Module not found | `debug_inspect_runtime` | `module`, `filter` |
| Old module still loaded | `debug_inspect_runtime` | check loaded scripts and cache |
| Plugin not loaded | `debug_inspect_plugin` | `name` |
| Plugin dependency missing | `debug_inspect_plugin` | check dependencies and errors |
| Plugin manager unsupported | `debug_inspect_plugin` | directory evidence only |

`loaded` requires the manager's loaded record. A same-named module cache is
`module_cached`, not `loaded`. A missing directory is `not_installed`.

When a plugin command exists but fails inside the plugin (for example a
backend or dependency requirement), do not guess the runtime value from these
static probes: after source review read `plugin-state.md` for the safe
explicit-JSON field query and effective-state report.

## Syntax, Tree-sitter and highlights

| Observation | Probe | Parameters to check |
| --- | --- | --- |
| Wrong node or injection | `debug_inspect_treesitter` | `buffer`, zero-based `row` and byte `col` |
| Parser unavailable | `debug_inspect_treesitter` | `parser.available`, `parser.source`, `basis` |
| Wrong colour | `debug_inspect_highlight` | `buffer`, byte `col` |
| Plugin extmark overrides syntax | `debug_inspect_highlight` | extmarks, priorities, final layer |
| Window-specific highlight | `debug_inspect_highlight` | per-window differences |

Neither probe creates a parser on a live instance. Without an attached parser
the Tree-sitter layer is `available: false` with `source: "unknown"`.

## State comparison and escape hatches

| Need | Probe |
| --- | --- |
| Compare options, keymaps, commands, autocmds, plugins or LSP | `debug_snapshot` |
| Reproduce in a clean or minimal configuration | `debug_sandbox` |
| Measure startup, callback or Lua cost | `debug_profile` |
| Narrow a stable failure to plugins | `debug_bisect_plugins` |

Use `debug_sandbox` and `debug_reproduce_issue` only after reading
`nvim-plugin-dev`. Use `debug_profile` and `debug_bisect_plugins` only after
reading `nvim-performance`.
