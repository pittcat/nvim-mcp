Resolve one Neovim instance for a follow-up operation

- Provide at least one of `pid`, `target`, `project` or `file`.
- `target` accepts an explicit socket path or TCP address even when `list_instances` returned no candidates; a single target is the whole search space.
- A unique match returns the verified instance; no connection is registered.
- Several matches return the candidates with PID, address, project and versions.
- No match returns the criteria that failed and any discovery warnings; `complete: false` means probing did not finish within its budget.
- Re-resolve after an instance exits or its project changes; do not reuse an old connection ID.
