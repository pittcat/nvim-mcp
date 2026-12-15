---
name: nvim-plugin-dev
description: Load a plugin under development in an isolated Neovim instance, replay fixed steps, compare before and after, and verify a fix with assertions without touching the working instance. Use when the user develops or patches a plugin and wants a reproducible check. Use nvim-debug for read-only diagnosis of a live instance and nvim-performance for timing.
---

# Verify a plugin change in isolation

This skill runs a copy of a configuration in an instance owned by the server.
The working instance is not modified. The copied configuration runs with the
current user's permissions, so isolation is not a permission boundary.

Read `references/connection-safety.md` first, especially the trusted
configuration rule.

## Workflow

1. **Describe the plan.** Call `debug_sandbox` with `action: "plan"` and the
   mode that matches the case:
   - `minimal`: reproduce with almost no plugins;
   - `user_config`: use a copy of the current configuration;
   - `custom`: use `config_path` and/or `plugin_dirs`;
   - `clean`: use an empty configuration;
   - `bisect`: start a plugin-set comparison.
   The plan returns the entry points, risks, plugin list and `trust_digest`.
2. **Confirm trust.** A mode that runs caller-supplied configuration
   (`user_config`, `custom`, `bisect`) requires `confirm_trusted: true`. The
   confirmation is bound to the exact plan digest. Ask the user whether the
   configuration is trusted before passing it, and pass a new confirmation
   when the configuration changes.
3. **Create the instance.** Call `debug_sandbox` with `action: "create"` and
   keep the returned `experiment_id`, `pid` and `private_root`. Each instance
   has private XDG directories and its own RPC socket, so it never appears in
   `get_targets`.
4. **Replay and assert.** Use `debug_reproduce_issue` with ordered `steps`.
   Step types include `open`, `lua`, `command`, `trigger`, `wait`, `query`
   and `assert`. Assertions use `eq`, `ne`, `gt`, `ge`, `lt`, `le`,
   `contains`, `truthy`, `falsy` and `exists`. The run stops at the first
   step that fails, times out or errors.
5. **Compare before and after.** Keep the failing assertion and the passing
   assertion from the same step list, with the same configuration and plugin
   revision, so the difference is attributable to the change.
6. **Clean up.** Call `debug_sandbox` with `action: "destroy"` and
   `experiment_id`, then confirm the instance is gone. Report the created
   owner and the cleanup result. If cleanup fails, give the remaining PID and
   directory so the user can remove it.

## Rules

- Only run steps the user trusts. `lua` and `command` steps execute arbitrary
  code with the user's permissions.
- `open` only accepts paths inside the experiment's private directory.
- Do not describe process isolation as permission isolation.
- Do not change the working instance to make the experiment match it.
- Do not claim a fix when the assertion was not run or the experiment could
  not be created.
- A timeout must include the cleanup result, not only the timeout.

## Failed or partial runs

When the configuration is not trusted, stop after the plan and report the
digest, entry points and risks. When creation fails, report the plan and the
failure; do not fall back to running the steps on the working instance.

When a step times out, the run is incomplete. Report which steps completed,
which assertion was reached and whether the instance was destroyed.

## Output

- Experiment ID, mode, PID and private root.
- The exact step list and the assertion result before and after.
- The configuration or plugin revision that changed.
- Cleanup result, including residual processes or directories.

## Limits

- The experiment is a copy; it cannot observe state that only exists in the
  working instance.
- `:checkhealth` runs in a separate child process and reports
  `component_missing` separately from a report that contains errors.
- A failure that depends on the user's real configuration must be reproduced
  with `user_config` and a trusted confirmation, not guessed.
