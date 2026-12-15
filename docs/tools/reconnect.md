Re-establish a dropped binding to the original instance

- Probes the current channel first: a live instance returns `status: "already_active"` and keeps its generation.
- A timed-out probe returns `unresponsive` without replacing the binding; retry later.
- A confirmed-dead binding is recovered only when a freshly discovered instance matches the original verified identity; the new address is bound under the same `connection_id` with a new `generation`.
- While a stale hint is remembered, repeated access to the ID still returns `error_type: "stale_connection"` and `suggested_action: "reconnect"` instead of an empty error; explicit `disconnect` clears the hint.
- A different PID at the old address, an unknown identity or an explicit disconnect is never inherited.
- A recently removed dead ID is remembered as stale for a short window (5 minutes, at most 64 IDs per session registry). Calling reconnect on it uses the stored verified identity and clears the stale hint on success; unknown IDs and never-connected dial failures stay distinct (`unknown_connection` / connection error) and are not treated as stale.
- A new binding for the same ID always gets a generation above the stale one, so old callbacks cannot overwrite the new connection.
- Recovery hints never authorize automatic replay of execution requests; reconnect only restores the binding, and the caller decides what to re-run.
- `already_active` and `reconnected` report the resulting `generation`; compare it before reusing the ID.
- Auto mode refreshes at low frequency and applies bounded backoff recovery on its own; manual mode needs this explicit call.
