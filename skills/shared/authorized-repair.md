# Authorized repair handoff

This guide is shared by `nvim-debug`, `nvim-config-fix` and `nvim-mcp`. Those
skills diagnose, reproduce in a copy or manage connections; a real repair is
always a separate, authorized action. Do not treat a diagnostic request as
permission to write configuration, switch a backend, build software or install
an external extension.

## Keep roles and authorization scopes separate

- `nvim-debug` diagnoses and reports evidence. It does not edit the real
  configuration or install anything.
- `nvim-config-fix` builds and verifies a candidate change only on a copy or
  inside a sandbox, then delivers a unified diff. It never applies the diff to
  the user's real configuration.
- `nvim-mcp` connects, identifies and inspects the instance. It does not
  silently widen a connection request into a repair.
- The host task (or another explicitly authorized workflow) performs the real
  operation after the user grants the exact scope. Reuse only a grant that
  already covers the operation; a general request to diagnose is not such a
  grant.

State each scope explicitly before writing:

1. **Configuration edit:** which file/path, exact lines and diff, and whether a
   backup or revert is available.
2. **Runtime switch/reload:** which instance, connection generation and PID,
   which in-memory setting or reload action, and how it will be verified in
   that same instance.
3. **Build or install:** which command, package/extension and destination,
   whether it needs network, and how a failure will be rolled back. A grant
   for one scope does not imply the others.

If only part of the repair is authorized, stop at the authorized part. For
example, with permission to edit configuration only: apply the copy-verified
diff if explicitly allowed, then report that the running instance still has
the old effective value; do not hot-switch the backend, build or install
anything. With full authorization, verify both the plugin's completion signal
and the resulting installed/business state before claiming recovery.

## Record state before every write

Before the first write, record:

- the confirmed target: `connection_id`, generation, PID, working directory
  and configuration root/entry; when two instances share the project, never
  pick one silently;
- the pre-change persistent configuration content or hash;
- the pre-change effective value and `source`/`basis` in the target instance;
- the original reproducing result or error, including the exact probe/step;
- the authorized scope and stop conditions.

Re-check the target identity immediately before each write; a reconnect,
generation change, ambiguous PID or concurrent edit is a stop condition, not a
reason to continue. Apply the smallest authorized change and keep the exact
commands or diff used.

## Verify three layers and report failures honestly

After an authorized change, report separately:

1. **Persistent configuration:** what the file now contains and its path.
2. **Effective value in the target instance:** what the instance reports now
   and when it was sampled; say explicitly if a restart is required and has
   not been verified.
3. **Original function result:** whether the failing command or user action
   now succeeds, using the same inputs and expected values as the baseline.
   Distinguish a Lua return, a plugin callback and final business state.

When the change fails clearly, restore only this task's reversible change and
only if no one else has modified that content in the meantime. Preserve
concurrent user edits and report them. If another action already produced an
external side effect (install, download, buffer edit, file write), do not hide
it; report what remains. If the outcome is unknown (timeout, connection loss,
late callback), verify side effects and the plugin's own state before deciding
anything; never automatically resend a write.

## Handoff content

Give the host task enough to act without re-diagnosing or guessing:

- that target identity and pre-change state;
- the authorized scope and what is explicitly not authorized;
- the exact proposed diff, commands or settings;
- the baseline failure and the verification steps/signals for success;
- cleanup and restoration evidence, remaining uncertainty and the next
  read-only check.

See `connection-safety.md` for general authorization and data rules. When a
plugin completes asynchronously, use the caller's execution and repair
contracts rather than assuming a synchronous return means completion.
