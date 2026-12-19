# Plugin diagnostics, Lua results and repair acceptance

- Date: 2026-12-19
- Baseline: `f6eb4eb`
- Scope: U1–U6 of `docs/plans/2026-12-19-1124-feat-plugin-diagnostics-lua-results-plan.md`

Deterministic checks and isolated installed workflows are reported separately
from independent Agent evaluation. Scripted workflows do not substitute for a
real Agent trajectory.

## Summary

| Unit | Result | Evidence |
| --- | --- | --- |
| U1 Short static diagnostic path | PASS (deterministic/package checks) | Static required files 32,800 bytes vs 36,423 baseline; `nvim-debug/SKILL.md` 119 lines; recursive installed-reference checks and package tests pass |
| U2 Plugin effective-state diagnosis | PASS (deterministic fixture) | `tests/plugin_diagnostics_eval.py` 4/4; two isolated instances return distinct backends, unloaded module keeps `load_count: 0`, only whitelisted fields returned, no credential in output |
| U3 Unified Lua result formatting | PASS | `cargo test --lib` execution/integration coverage; exact 1 MiB and +1 byte boundaries, strict/auto/debug conversion matrix, waiters and invalidation metadata |
| U4 Default switch and migration | PASS | Omitted/`auto` equivalence on legacy/observe/auto_dismiss; explicit `debug`/`json` compatibility; preflight refusals send zero Lua; docs/changelog migration notes |
| U5 Authorized repair and async verification | PASS (deterministic contract) / BLOCKED (independent Agent drill) | New installed references; async callback early-return and outer-deadline scenarios preserve single launch in `plugin_diagnostics_eval.py`; real independent Agent trajectory not available |
| U6 Installed and upgraded verification | PASS (simulated baseline upgrade) | `skills_catalog`/`skills_cli`/`skills_install` pass; `f6eb4eb` skill files upgrade produced 34 conflicts without partial writes, preview wrote nothing, forced upgrade updated existing refs and first-wrote new refs, preserved user `notes.md`, reinstall reported 0 create/0 replace |

## U1 Static loading and rule reachability

`nvim-debug/SKILL.md` is 119 lines (target 80–120). The common static plugin
failure case requires, once each:

| File | Bytes |
| --- | ---: |
| `skills/nvim-debug/SKILL.md` | 6,647 |
| `skills/shared/connection-safety.md` | 10,341 |
| `skills/nvim-debug/references/symptoms.md` | 3,687 |
| `skills/nvim-debug/references/plugin-state.md` | 4,216 |
| `skills/shared/connection-operations.md` | 7,909 |
| **Total** | **32,800** |

The baseline total for the three original static files was 36,423 bytes. The
new total includes the plugin-state guide and connection operations reference;
no authorization rule was removed intentionally.

Rule moves:

| Rule area | New location |
| --- | --- |
| Remote SSH hosts, Quickfix/review lists, review marks, temporary trace/snapshot | `skills/shared/connection-operations.md` (distributed to all nine skills) |
| Live capture consent | `skills/shared/connection-operations.md` and detailed workflow in `skills/shared/live-debug.md` |
| Working-instance live UI and terminal evidence | `skills/shared/ui-automation.md` |
| Plugin effective state and safe getter query | `skills/nvim-debug/references/plugin-state.md` |
| Authorized repair handoff | `skills/shared/authorized-repair.md` (`nvim-mcp`, `nvim-debug`, `nvim-config-fix`) |
| Asynchronous callback/background execution | `skills/shared/async-execution.md` (`nvim-mcp`, `nvim-debug`) |

The recursive installed-reference test resolves both `references/...` and bare
shared names, and a negative case deletes `references/plugin-state.md`
(nvim-debug) or `references/connection-safety.md` (other skills) to prove the
missing resource is detected. `nvim-config-fix` contains neither
`interaction-state.md` nor `async-execution.md`, matching its installed
resources.

## U2 Plugin-state fixture evidence

`python3 tests/plugin_diagnostics_eval.py` installs `nvim-debug` through the
CLI outside the source tree, validates the installed JSON examples against the
live `tools/list` schema, and runs them against disposable Neovim instances.

- Two instances with distinct fixture backends returned connection IDs
  `8c078f5`/`b8f8a6c` (run-dependent), observed backends `s2t-default` and
  `other-effective`, and `dependency_ok` false/true respectively. Layers were
  kept separate: default, user override, runtime cache and observed value.
- Simulated credential tokens were absent from raw-message and probe output.
- The safe example returned only `{observed, backend, dependency_ok}` for the
  loaded case.
- With `demo_plugin` unloaded and a `package.preload` loader present, the
  example returned `observed: false`, `state: "unknown"`,
  `reason: "module_not_loaded"` with `load_count: 0`, `health_calls: 0` and
  module still unloaded.

## U3/U4 Lua result formatting and compatibility

Automated evidence:

- `cargo test --lib server::execution::tests::test_result_format_and_size_limit_helpers`
  passed: string/multiline/boolean/array/nested map/nil JSON, binary/invalid
  UTF-8/non-string key/non-finite float/extension categories, strict errors,
  Debug equality, exact 1 MiB fallback boundary and +1 byte rejection.
- `test_u3_monitored_results_match_legacy_and_errors_are_distinct` passed:
  default/`auto` equivalence for monitored observe, nil present as null vs
  missing result, strict `conversion_failed`, auto fallback metadata at the
  same revision, conversion/fallback/status queries executed Lua once, timeout
  unknown without fallback metadata, exact 1 MiB retention, +1 byte
  `result_too_large`, and oversized Debug fallback clears `result_format`/
  `fallback_reason`.
- `test_u3_waiters_wake_promptly_and_cancelled_initial_request_keeps_record`
  passed: multiple waiters receive the same terminal fallback revision;
  cancelling one subscriber leaves the other; late status query returns the
  same metadata; original launch count stays one.
- `test_u3_sessions_and_generations_do_not_share_execution_records` passed:
  cross-session/cross-generation invalidation returns `execution_unavailable`
  without result or fallback metadata; list entries omit result/fallback
  details.
- `test_exec_lua_default_auto_preserves_explicit_formats` passed: omitted and
  explicit `auto` match; explicit `debug` keeps Debug text; strict `json`
  errors; fallback does not re-execute Lua; unknown format is rejected before
  side effects with all three allowed values.
- `test_interaction_state_examples_match_tool_schemas` passed: all JSON examples
  from `interaction-state.md` and `async-execution.md` deserialize; `interaction`
  belongs to `exec_lua`; `after_revision`/`wait_ms` belong to
  `execution_status`.
- `test_u5_documented_monitored_examples_work_through_mcp` passed using the
  actual documented request examples through MCP.
- `test_monitored_exec_preflight_refuses_existing_prompt_and_unavailable_baseline`
  passed with stub send counters at zero for both `existing_prompt` and
  `baseline_unavailable`.
- U4 prompt tests passed: guarded `auto_dismiss` consumes one target prompt
  only and leaves the following confirmation selector unanswered; missing
  server/plugin grants, revocation and cancelled initial request do not send
  input; omitted and explicit `auto` format paths match.
- `test_u4_experiment_auto_dismiss_consumes_once_and_keeps_next_selector_empty`
  passed while preserving the original experiment step result shape.

Migration is documented in `docs/tools.md`, `docs/usage.md`, `CHANGELOG.md`
and the bundled skill references. Callers parsing Debug text pass
`format: "debug"`; strict JSON callers pass `format: "json"`; built-in queries
for older servers keep explicit `debug`/`json`; `format: "auto"` is distinct
from `interaction: "auto_dismiss"`.

## U5 Authorized repair and asynchronous verification

Installed reference checks and catalog/install tests confirm:

- `authorized-repair.md` is distributed to `nvim-mcp`, `nvim-debug` and
  `nvim-config-fix`; it separates configuration edit, runtime switch/reload and
  build/install scopes, records pre-write target/state, distinguishes the three
  verification layers, restores only this task's unmodified reversible change
  on explicit failure, and retains concurrent edits/external side effects.
- `async-execution.md` is distributed only to `nvim-debug` and `nvim-mcp`,
  links the co-installed `interaction-state.md`, and covers bounded callback
  waits, early Lua return, outer deadline `result_unknown`, late callbacks with
  start count one, and interrupted-initial-response recovery without resends.
- `tests/plugin_diagnostics_eval.py` AE4 check passed:
  - early return reported `{started: true, completed: false, callback_ok: false}`
    while plugin state remained incomplete, then the delayed callback completed
    with `starts: 1`;
  - outer deadline returned `result_unknown` without a result, the late callback
    still completed the original launch (`starts: 1`), and `execution_status`
    stayed `result_unknown` without result leakage.

The existing Cargo integration test covers interrupted initial request recovery
via same-session/same-generation `execution_status list` and cancellation of a
single status waiter. Groups, partial authorization and callback-failure
restoration are documented as host-task/handoff contracts; a live independent
Agent trajectory exercising those branches is **BLOCKED** in this session
because no independent Agent evaluator was available. Scripted evidence above
must not be read as that trajectory.

## U6 Installed and upgraded workflows

Executed commands:

| Command | Result |
| --- | --- |
| `cargo test --bin nvim-mcp skills::` | 25 passed |
| `cargo test --lib server::tools::tests` | 9 passed |
| `cargo test --lib server::execution::tests` | 6 passed |
| `cargo test --lib test_u3...`, `test_u4_working_instance...`, `test_u4_experiment...`, `test_u5_documented...`, `test_exec_lua_default...` | passed |
| `cargo test --test skills_catalog --test skills_cli --test skills_install` | 8/12/15 passed |
| `python3 tests/live_debug_eval.py` | 5/5 checks passed |
| `python3 tests/plugin_diagnostics_eval.py` | 4/4 checks passed |
| Simulated `f6eb4eb` installed files + current `skills install` | blocked exit 1 with 34 conflicts and no new files; `--force --dry-run` wrote nothing; forced upgrade updated existing refs and first-wrote new refs; user `notes.md` preserved; reinstall reported 0 create/0 replace |
| `cargo clippy --all-targets --all-features -- -D warnings` | passed |
| `rustfmt --edition 2024 --check` on changed Rust files | passed |
| Full Rust suite (`./scripts/run-test.sh -- --show-output`) | see environment notes below; 445 lib tests, 29 bin tests and all reached integration binaries passed with the macOS path test excluded; parallel-only swap-file/port flakes passed individually |

The baseline upgrade was reconstructed from `git archive f6eb4eb skills` in an
isolated temporary directory with the old catalog's installed reference layout
(shared safety/interaction/live/runtime/UI copies, plus a user-owned
`nvim-debug/notes.md`). New files installed by the upgrade: connection
operations for all skills, plugin state for `nvim-debug`, authorized repair for
`nvim-mcp`/`nvim-debug`/`nvim-config-fix`, and async execution for
`nvim-mcp`/`nvim-debug`; `nvim-config-fix` did not receive the async or
interaction references. Existing `SKILL.md` and
`references/interaction-state.md` were updated byte-for-byte.

Full-suite environment notes:

- `neovim::integration_tests::test_read_document_checked_refuses_changed_context`
  fails on this macOS host because the temporary path `/var/...` resolves to
  `/private/var/...` inside Neovim. The affected code path is untouched by
  this change and the failure is pre-existing/environmental.
- `debug_probe::p05_osv_recovery_after_client_disruption` and
  `debug_lifecycle::l05_local_stop_after_lost_mcp_destroys_target_queue_by_read_deadline`
  failed only under parallel full-suite execution with Neovim swap-file errors
  (`E303`/`E300`) and passed when run individually. `server_cli::http_cli_without_log_file_writes_diagnostics_to_stderr_not_stdout`
  failed once in the parallel run and passed individually.
- `pre-commit` and `markdownlint-cli2` are not installed in the environment, so
  `pre-commit run --all-files` could not be executed. The Rust fmt/clippy
  checks and all deterministic Python checks above were run directly. This
  packaging/hook check is **BLOCKED**, not marked PASS.

## Remaining open item

- Independent Agent blind evaluation of AE1–AE4 on the installed skills was
  not available; deterministic fixtures, installed package tests and MCP
  integration tests above pass. This item remains **BLOCKED**, not marked PASS.
