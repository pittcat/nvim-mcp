Inspect exactly one verified Neovim instance

- Provide at least one of `pid`, `target`, `project` or `file`.
- `project` matches a project root or one of its subdirectories.
- `file` only matches files that are already loaded in the instance; it never opens a file.
- Returns the identity, project, loaded-buffer summary and probe capabilities.
- Ambiguous or empty results return the candidate list or the unmet criteria; choose a narrower selector.
- This tool does not register a connection. Use `connect` after inspecting.
