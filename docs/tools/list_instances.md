Discover verified Neovim instances without connecting or registering a connection

- Covers plugin sockets, native Neovim runtime sockets, `$NVIM` and explicit addresses.
- Custom socket paths (for example a custom `--listen` address) may not be auto-discovered; pass them in the optional `targets` array of socket paths or TCP addresses to add them to the default candidates. Omitting `targets` or passing an empty array keeps the default discovery scope.
- Defaults to the current project; pass `all: true` to list every project. `all` only controls the project filter and does not widen the directories scanned.
- Each entry includes `pid`, `cwd`, `project_root`, `source`, `aliases` and `version`.
- An empty list is a successful result; read `warnings` and `complete` to distinguish no candidate addresses, candidates that could not be verified (unreachable, another project or excluded sandbox), and probing that did not finish within its budget.
- When no candidate addresses are found, start an instance with `--listen` or supply an explicit address: pass `targets` here, or call `resolve_instance` with `target` (for example `resolve_instance {"target": "/tmp/custom.sock"}`) before connecting.
- Use `inspect_instance` or `resolve_instance` before connecting when more than one entry matches. Listing never binds or replaces a connection; re-verify after a restart because the process identity changes.
