Discover verified Neovim instances without connecting or registering a connection

- Covers plugin sockets, native Neovim runtime sockets, `$NVIM` and explicit addresses.
- Defaults to the current project; pass `all: true` to list every project.
- Each entry includes `pid`, `cwd`, `project_root`, `source`, `aliases` and `version`.
- An empty list is a successful result; `warnings` explains missing or partial discovery.
- Use `inspect_instance` or `resolve_instance` before connecting when more than one entry matches.
