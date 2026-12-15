Re-establish a dropped binding to the original instance

- Probes the current channel first: a live instance returns `status: "already_active"` and keeps its generation.
- A timed-out probe returns `unresponsive` without replacing the binding; retry later.
- A confirmed-dead binding is recovered only when a freshly discovered instance matches the original verified identity; the new address is bound under the same `connection_id` with a new `generation`.
- A different PID at the old address, an unknown identity or an explicit disconnect is never inherited.
- `already_active` and `reconnected` report the resulting `generation`; compare it before reusing the ID.
- Auto mode refreshes at low frequency and applies bounded backoff recovery on its own; manual mode needs this explicit call.
