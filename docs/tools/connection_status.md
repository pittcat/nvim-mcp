Report this session's Neovim connections

- Lists only connections held by the current MCP session.
- Each entry includes `connection_id`, `target`, `generation`, `state`, `identity` and `last_probe_ms`.
- `state` is `active` after an answer and `unresponsive` after a timed-out probe.
- Confirmed-dead connections are removed from the list; an empty list is a success.
- Compare `generation` before reusing an ID: a replaced instance gets a new generation.
