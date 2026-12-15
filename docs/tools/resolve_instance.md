Resolve one Neovim instance for a follow-up operation

- Provide at least one of `pid`, `target`, `project` or `file`.
- A unique match returns the verified instance; no connection is registered.
- Several matches return the candidates with PID, address, project and versions.
- No match returns the criteria that failed and any discovery warnings.
- Re-resolve after an instance exits or its project changes; do not reuse an old connection ID.
