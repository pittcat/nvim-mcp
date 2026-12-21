---
name: nvim-config-fix
description: Diagnose a user's Neovim configuration read-only, reproduce the symptom in an isolated sandbox with the host data directory, verify a candidate fix on a copy, and return an applicable configuration diff suggestion. Never writes the user's real configuration. Use when a config option, keymap, autocmd, plugin load or startup error is suspected. Use nvim-plugin-dev for plugin source changes and nvim-debug for a single live probe.
---

# Fix a Neovim configuration without touching the real files

This skill follows the F1 flow: read-only diagnosis on the working instance →
sandbox reproduction with the host data directory → verify a candidate fix on
a copy → output a diff suggestion.

Read `references/connection-safety.md` first. The default is read-only. For
remote hosts or connection operations read `references/connection-operations.md`.
When runtime variable snapshots or call tracing are involved, also read
`references/lua-runtime-debug.md`. This skill verifies fixes only on a copy or
in a sandbox and delivers a diff; read `references/authorized-repair.md` for
the handoff boundary, three-layer reporting and failure restoration rules.
Real configuration, runtime reload, build or install actions belong to an
explicitly authorized host task.

## Rules

- **Diagnose and verify on a copy only**: do not write the user's real
  configuration, switch the live instance or install anything. Follow
  `references/authorized-repair.md` when handing a verified diff to the host
  task and report persistent config, target effective value and original
  function result separately.
- **不写入用户真实配置**: this skill never writes the user's real config or
  `$HOME/.local/share/nvim`. All edits happen on a copy or inside the sandbox
  private directory.
- **输出 diff 建议**: the deliverable is a unified diff (or exact
  before/after snippets with file paths) that the user can apply themselves.
- Process isolation is not permission isolation. Sandbox modes that execute
  caller configuration, and clean/minimal runs with `seed_data_from` or
  `data_dirs`, require `confirm_trusted: true` and `trust_digest` equal to the
  plan digest.
- Do not claim the fix works unless the reproducing assertion failed before
  and passed after, with the same inputs and expected values.
- `ready` only means the RPC channel is reachable, not that the configuration
  loaded cleanly. Before and after a change, inspect startup messages,
  `v:errmsg` and behavior assertions. Keep an experiment whose startup
  reported errors alive for inspection instead of treating `ready` as proof.

## Workflow

1. **Identify the working instance (read-only).** If no connection is bound,
   use `list_instances` and `inspect_instance` to pick the user's editor;
   sandbox instances are excluded from discovery, so a listed instance is a
   real editor, not an experiment. Call `debug_get_environment` with
   `connection_id` and compare PID, working directory, configuration root and
   buffer with the project the user named. Call `debug_get_messages` for
   recent errors. Re-check the PID before every later probe: the read-only
   findings must come from the user's instance, not from a sandbox.
2. **Run focused read-only probes.** Prefer `diagnose` for keymap, option,
   command, plugin, autocmd or lsp with `detail: "summary"`; expand evidence
   or page `full`, and use `since_revision` for before/after diffs. Old probes
   remain the fallback when `diagnose` is absent. Stop on permission denial;
   `revision_invalidated` or `context_changed` requires a full re-read. Then,
   depending on the symptom:
   - `debug_inspect_option` for option values and where they were last set;
   - `debug_inspect_keymap` for mappings and their definitions;
   - `debug_inspect_autocmd` for autocmd groups and callbacks;
   - `debug_inspect_command` for user commands;
   - `debug_inspect_runtime` for module candidates and runtimepath order;
   - `debug_inspect_plugin` for lazy.nvim install/load state and recorded
     errors;
   - `debug_inspect_lsp` / `debug_inspect_treesitter` /
     `debug_inspect_highlight` when the symptom involves language servers,
     syntax or highlighting.
   Record each finding with its `source` (`observed` or `inferred`).
3. **Plan a `user_config` sandbox.** Call `debug_sandbox` with
   `action: "plan"`, `mode: "user_config"`, `config_path` (configuration
   directory or init file). To load installed plugins without the network:
   - `seed_data_from`: a host XDG data directory (for example the user's
     `nvim` data directory containing `lazy/` and `lazy-lock.json`) copied
     into the private XDG data directory; changes never write back;
   - or `data_dirs`: host data directories added to the runtimepath in place
     (not read-only, no copy, `isolation_not_guaranteed: true`).
   Network access is disabled by default (`allow_network: false`). The plan
   reports `network_allowed`, `network_boundary`, `data_sources`,
   `plugins.detected`, `plugins.missing`, `plugins.warnings` and
   `plugins.conflicts`. Lock declarations are collected from the config
   directory, seed and data directories in supported layouts, then compared
   with the directories actually mounted or copied; a listed name means "not
   found in this sandbox", not that the host is missing it. Malformed or
   unreadable lock files are reported with their source. If plugins declared
   in `lazy-lock.json` are missing, report those names instead of a generic
   startup failure. Use `startup_timeout_ms` (default 60000, maximum
   180000) and `ttl_ms` (default 900000) as needed.
4. **Create and reproduce.** Confirm the plan digest with the user and call
   `debug_sandbox` with `action: "create"`, `confirm_trusted: true` and the
   exact `trust_digest` from the plan (`plan.trust_digest`). `ready` only
   means the RPC channel is reachable: inspect startup messages
   (`messages` probe), `v:errmsg` and behavior assertions, and keep the
   experiment alive for inspection when startup reported errors. Use
   `debug_reproduce_issue` or `debug_sandbox` `action: "run"` with fixed
   steps (`query`, `assert`, `lua`, `command`, `keys`) to reproduce the
   original symptom. Keep the failing steps as the baseline.
5. **Build a candidate fix on a copy, never on the real config.** Copy the
   relevant configuration files to a scratch directory outside the user's
   real config, apply the candidate change there, and plan/create a second
   `user_config` sandbox with that copy as `config_path` (same data
   directory settings). Re-run the identical step list and expected values.
   Use probes such as `window`, `complete`, `extmarks`, `statusline` or
   `keys` when the fix affects visible behavior.
6. **Compare and report.** Compare the two experiments
   (`debug_sandbox` `action: "compare"`) or their verdicts. Produce the
   diff suggestion:
   - file path relative to the configuration root;
   - the exact old lines and new lines (unified diff);
   - the command/steps that proved the before and after results;
   - the plugin list, `seed_data_from`/`data_dirs` used and whether network
     was allowed.
   Present the diff for the user to apply; do not apply it.
7. **Clean up.** Destroy every experiment with `debug_sandbox`
   `action: "destroy"`, check `cleanup`, and confirm `action: "list"` shows
   no live experiments. After a restart, use read-only `action: "list_orphans"`
   and only clean a `reclaimable` candidate with `action: "cleanup_orphan"`,
   `confirm_cleanup: true`, its `candidate_id` and fresh `cleanup_digest`;
   report non-reclaimable reasons and never delete by prefix/PID. Leave the
   scratch copy paths in the report so the user can remove them if needed.

## Runtime values and hook boundaries

Use `debug_session` live capture only with explicit consent and the smallest
scopes, and breakpoint snapshots only with an authorized file/root, variable
allowlist and bounded `max_hits`. Frozen stack values from `debug_stack` are
read-only evidence, never a reason to write the user's live config. Respect
`hook_conflict`/`hook_replaced`: if another plugin or profiler owns the Lua
hook, stop and report it instead of installing a competing hook. Missing
capabilities on older server/plugin pairs are reported and routed to
read-only probes or a controlled sandbox reproduction; never bypass consent
or inject hooks through `exec_lua`. Candidate fixes are applied only to a
copy/sandbox and proven with matching failure and pass evidence.

## Failure branches

- `confirmation_required`: stop, show the new plan (including its
  `trust_digest`) and ask for confirmation; do not retry with the old digest.
- `sandbox_start_failed`: report `stage`, `log_tail`, `cleanup`,
  `residual_pid`, `plugins.missing` and any network-disabled evidence.
- Missing plugins: report the exact names from `plugins.missing` as not
  found in this sandbox; do not enable network, infer the host lacks them, or
  claim the configuration is broken. Include any `plugins.warnings` source
  paths and `plugins.conflicts`.
- The symptom does not reproduce in the sandbox: report the difference
  between sandbox and live environment (config copy, data directory,
  runtimepath order, startup timing); do not fabricate a fix.
- A rendering/layout difference between copies: capture the same fixed frame
  from each experiment (or read each experiment's own screen resource) and
  use region/`text_at`/per-line `pattern` evidence to separate a rendering
  problem from a configuration problem before proposing a change.

Read `references/ui-automation.md` for shared backend, region, evidence and
recovery rules. Reproduce the copy's visible behavior with batch steps
(`screen_wait` instead of fixed delays, explicit `since`/`frame_id`
baselines), compare before/after with `screen_diff` or `compare`, and cite the
same-frame failure evidence (`frame_id`, `position`, `expected`, `actual`,
bounded `excerpt`). Use structured `structuredContent` when present, keep old
text parsing compatible, and read screen resources per experiment without
renewing TTL or crossing sessions. Only submit the diff suggestion; never
write the user's real configuration.

## Output

- Read-only findings with tool names and `source` labels.
- Sandbox plan summary: mode, data sources, `plugins.detected`,
  `plugins.missing`, `network_allowed`, `isolation_not_guaranteed`.
- Reproducing steps and before/after assertion results.
- The diff suggestion (not applied).
- Cleanup results and any residual processes/directories.

## Limits

- The skill never writes to the user's real configuration or plugin
  directory.
- A reproduction that needs the live instance's unsaved buffers or external
  services may not be reproducible in the sandbox; report that limit.
- `link` and `data_dirs` make the plan read the working tree;
  `isolation_not_guaranteed` is marked in that case.
- Sandboxes are separate instances excluded from discovery. Do not present a
  sandbox result as the user's live state, and do not leave an experiment
  running after the report; cleanup is part of the delivered result.
