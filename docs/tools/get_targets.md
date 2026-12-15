Discover available Neovim socket paths

- `get_targets` returns a path array of live plugin and native runtime sockets
  across **all projects** (including candidate sockets whose process has not
  been identity-verified); it does not filter by project and returns an empty
  success result when none are live.
- Only invoke this tool if no active Neovim connections exist.
- Do not treat the returned paths as verified instances: a socket can belong
  to another project, another user, or a process that replaced the original
  editor.
- To select an instance:
  1. Prefer `list_instances` or `resolve_instance` and verify the project root
     and identity (`pid`, `cwd`, `servername`).
  2. Call `inspect_instance` for the candidate and check the working
     directory, project root and loaded buffers against the project the user
     named.
  3. Bind with `connect` and `expected: {pid, servername}` when the identity is
     known.
- When more than one candidate or instance matches, stop automatic selection:
  report the candidates and ask the user which one to use. Never pick the
  first listed target.
- Discovery never deletes candidate paths; stale sockets are skipped but left
  for their creator to clean up.
