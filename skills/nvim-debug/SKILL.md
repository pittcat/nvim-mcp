---
name: nvim-debug
description: Diagnose keys, options, commands, autocommands, runtime loading, plugin state, messages, Tree-sitter and highlights in a live Neovim instance, with the effective value and its source. Use for general editor behavior faults. Use nvim-lsp-debug for language server attachment, jump or formatting faults and nvim-performance for timing.
---

# General Neovim diagnostics

This skill maps a symptom to a read-only probe, keeps the evidence and reports what could not be checked. It does not restart Neovim and does not change configuration.

Read `references/connection-safety.md` first, then
`references/symptoms.md` for the symptom-to-probe table. Before acting in an
advanced path, read its contract: plugin command failure or nested effective
config → `references/plugin-state.md`; remote host, Quickfix/review lists,
review marks or temporary traces/snapshots →
`references/connection-operations.md`; transient fault already gone →
`references/live-debug.md`; waiting prompt, custom UI clue or monitored call →
`references/interaction-state.md`; scoped call tracing, breakpoint snapshots
or replay → `references/lua-runtime-debug.md`; visible screen, float, mode,
menu or terminal fault → `references/ui-automation.md`; authorized repair or
asynchronous plugin completion → `references/authorized-repair.md` and
`references/async-execution.md`.

## Workflow

1. **Pin the instance.** If no connection is bound, call `list_instances` and
   `inspect_instance`; confirm the binding with `connection_status` and call
   `debug_get_environment`. Report `connection_id`, PID, working directory,
   configuration root and entry, and the current buffer. Every later probe
   targets that same instance; never reuse evidence across instances.
2. **Read messages first.** Call `debug_get_messages` with a small `limit`.
3. **Select the probe.** Follow `references/symptoms.md` and ask the narrowest
   question that confirms or rejects the user's hypothesis.
4. **Page and cite.** List answers carry `page` cursors and totals. Keep each
   record's `source` and `basis`; never merge `inferred` into `observed`.
5. **Report.** Give the effective value, where it was set, the evidence, the
   evidence gaps and a concrete re-check step.

## Probe choices

| Symptom | Probe |
| --- | --- |
| Key does nothing or does the wrong thing | `debug_inspect_keymap` |
| Option has an unexpected value | `debug_inspect_option` |
| User command missing or redefined | `debug_inspect_command` |
| Autocommand does not fire | `debug_inspect_autocmd` |
| Module not found or old code loaded | `debug_inspect_runtime` |
| Plugin not loaded, wrong version | `debug_inspect_plugin` |
| Tree-sitter highlight or node looks wrong | `debug_inspect_treesitter` |
| Wrong colour or highlight group | `debug_inspect_highlight` |
| Message or startup error | `debug_get_messages` |
| Compare two states | `debug_snapshot` |

Prefer `diagnose` for the six topics (stable IDs, status, bounded summary, `expand`/`page`, `since_revision` diffs); fall back to old probes when absent. Re-read fully on `revision_invalidated`/`context_changed`, stop on denial.

## Lua module load failures

`exec_lua` errors reporting `loop or previous error loading module` keep the original error and add `hint` (`type` `lua_module_load_failed`, optional reliable `module`, and advice to find the first failing load, check dependencies and circular `require`); monitored terminal `error` from `execution_status` matches. Do not loop `require`.

## Plugin command failures and effective state

When a command exists but fails inside a plugin (for example a backend or
dependency requirement), read `references/plugin-state.md`. Inspect loaded
module source and the getter call chain first: a getter may call an initializer
such as `load_if_needed()`, so “module loaded” does not prove the getter is
side-effect free. If safety cannot be proven, report only static inference.
Query only whitelisted fields with explicit `format: "json"`, a finite timeout
and minimal scope; never return credentials or unrelated configuration.
Distinguish default, user override, runtime cache and observed effect, and
label missing evidence `unknown`. Report the confirmed instance's own messages,
default value, override source, effective backend and missing dependencies;
ignore another same-project instance.

## Advanced diagnostic paths

The named reference holds the full contract. Key requirements:

- **Transient faults:** use `debug_session` only after explicit target/scope
  consent through the local prompt. Refusal, `plugin_incompatible` (protocol
  2), `collector_install_failed` or `collector_invalid_receipt` stops without
  bypass. Report gaps and cleanup exactly; never reuse a session after
  reconnect.
- **Waiting prompts:** use `get_editor_state` and monitored `exec_lua`
  (`interaction: "observe"` or explicit `"auto_dismiss"`) with a finite
  `timeout_ms`. Auto Enter requires every layered local grant and a confirmed
  hit-enter prompt; pager, confirmation, password, input, override, auth and
  selection prompts always go to the user. A timeout is unknown; never replay.
- **Runtime tracing (P1):** only when schema and target advertise `calls` or
  `variables`; respect `hook_conflict`, `hook_replaced`, `source_changed`,
  `path_outside_scope`, `denied_variable`, `hit_evicted` and `invalid_ref`.
  Never inject hooks through `exec_lua`.
- **Observation and UI:** `debug_trace` proves an event fired, not the callback;
  `debug_snapshot` compares states. Prefer isolated UI experiments with waits,
  diffs and assertions; `debug_ui` needs its own explicit target/scope prompt.
- **Minimization and regression:** after a draft is gap-free or the user supplies a complete reviewed step sequence, `debug_reduce_repro` can minimize it with fresh isolated trials. Run `plan` first, then `start` with `plan_id`, `plan_digest` and `confirm: true`; never reuse a stale confirmation. Gaps, invalid trials, OTHER failures and FLAKY results are not proof of the same fault; export previews a patch, and writing requires `project_root`.
- **Lists and marks:** read without changing the editor; publish only on
  request and only when advertised, otherwise return copyable text. Review
  marks never edit source or buffer text.

## Escalation

- Language server attachment, jump, diagnostics or formatter faults: switch to `nvim-lsp-debug`.
- Reproducing a failure in isolation or comparing plugin sets: switch to
  `nvim-plugin-dev`.
- Startup time or callback cost: switch to `nvim-performance`.
- Applying a configuration fix: hand off to `nvim-config-fix` or the authorized
  host task; this skill only diagnoses.

## Output and limits

- The effective value, definition location and source instance, with the probe `basis`, truncation, pagination, `warnings`, remaining hypothesis and exact next check. For plugin/config claims, separate persistent config, current effective value, restart-only confirmation and original function result.
- A static probe cannot prove a callback ran; use `debug_trace` or
  `debug_session`. P0 capture does not name the callback. Plugin state uses the
  loaded manager's table; an unsupported manager yields directory evidence with
  unknown load state. Highlight and Tree-sitter use only attached parsers; the
  live instance is never modified to create one. Messages and probe results
  belong to one instance; never merge them across editors.
