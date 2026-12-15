# Neovim Configuration and Plugin Diagnostics - Verification Record

Plan: `docs/plans/2026-12-14-2306-feat-neovim-plugin-diagnostics-plan.md`

Date: 2026-12-15

## Environment

| Item | Value |
| --- | --- |
| Neovim | v0.13.0 (LuaJIT 2.1.1795877850) |
| Rust | rustc 1.99.1, cargo 1.99.1 |
| StyLua | 2.4.0 |
| lazy.nvim sample | local fixture `sample-1` in `src/testdata/debug/plugins/lazy-sample`; plus upstream copy of lazy.nvim at commit `306a05526ada86a7b30af95c5cc81ffba93fef97` (2025-12-17T11:32:42Z, MIT) in `src/testdata/debug/plugins/lazy-upstream` |
| LuaJIT sampler | available (`jit.profile`, reported per run in `debug_profile`) |
| Test configurations | local copies under `src/testdata/debug/` only |

Not available in this environment: `nix`, `pre-commit`, `markdownlint-cli2`.
Their checks were replaced by the direct commands listed below; the Markdown
lint was not run.

## Commands and results

| Check | Command | Result |
| --- | --- | --- |
| Build | `cargo build --bin nvim-mcp` | passes |
| Full test suite | `NO_PROXY=127.0.0.1,localhost cargo test -- --test-threads=4` | 152 passed, 0 failed (the proxy environment variable must be bypassed for the local HTTP tests) |
| Clippy | `cargo clippy --all-targets --all-features -- -D warnings` | no warnings |
| Rustfmt | `cargo fmt --all -- --check` | clean for every file this change touches; `src/logging.rs` and `src/main.rs` are pre-existing differences and were left as committed |
| StyLua | `stylua --check src/server/lua/debug/ src/testdata/debug/ lua/nvim-mcp/init.lua` | not available in this environment (`stylua` not found); Lua files were formatted to the existing style by hand |
| Documentation coverage | `server::tools::tests::test_every_static_tool_is_documented` | every built-in tool is named in `docs/tools.md` |

The integration tests start the compiled `nvim-mcp` binary, so the binary must
be built before `cargo test` (as `scripts/run-test.sh` does).

## Unit results

| Unit | Input | Expected | Actual |
| --- | --- | --- | --- |
| U1 | Nested table through `exec_lua` with and without `format: json`; argument with quotes and newlines; blocking call with `timeout_ms` | Old format unchanged; JSON equal to the table; argument verbatim; timeout reported and not retried; late answer not delivered to the next call | as expected (`test_exec_lua_keeps_debug_format_and_adds_json`, `test_execute_lua_with_args_*`, `test_bounded_lua_timeout_does_not_leak_into_next_call`) |
| U2 | Two instances of the same project; empty history; long Chinese multi-line message | Different PIDs; empty page; paginated lines without mojibake; dynamic tool named `debug_trace` refused, `trace` accepted | as expected |
| U3 | Buffer-local `gd` over a global mapping in a Go buffer without a client; two windows with different `number`; two `BufWritePre` callbacks; global and buffer-local command | Both facts reported with the global definition kept; per-window values; conflicting target refused; both callbacks listed with unknown line where absent; no command run | as expected |
| U4 | Two runtimepath entries with the same module; cached module without a file; lazy.nvim sample with loaded, not loaded, not installed and cyclic plugins; no manager | Candidates only when evidence is missing; statuses `loaded`, `not_loaded`, `not_installed`, `unknown`; nothing loaded by the query | as expected |
| U5 | Two HTTP sessions on one shared connection; reconnect to the same address | Session B cannot read or delete session A's snapshot or trace; session A keeps its records; trace handle refused after reconnect | as expected |
| U6 | One save with two registered callbacks; capacity 2 with three events; two parallel traces; expiry | One `BufWritePre` event recorded, registration count not used; oldest event dropped and visible in the cursor; stopping one trace keeps the other and the user group; expired trace leaves no listener | as expected |
| U7 | Same configuration in two processes; added mapping, removed callback, changed option; disconnect; unnamed buffer | Empty diff for internal ID changes; only the real changes reported; diff still works after disconnect; unnamed buffers listed as uncomparable | as expected |
| U8 | `clean`, `minimal`, `user_config`, `custom`; failing and hanging configuration; cancellation; escaping symlink | Private XDG and working directories; no experiment in `get_targets`; failure, hang and cancellation leave no process or directory; symlink refused; working file unchanged | as expected |
| U9 | Duplicated registration before and after a fix; wait that never succeeds; health for an existing and a missing component | Verdict `fail` then `pass`; later steps not executed after a failed assertion or a timeout; `checked` versus `component_missing` | as expected |
| U10 | Buffer without a client; in-process client without `definition`; missing parser; Lua buffer | Different basis for "no client" and "client lacks the capability"; parser reported missing; node and captures reported when the parser exists | as expected |
| U11 | Chinese text with byte columns; extmark layers; link chain; link cycle; changed link; out-of-range position | Byte columns; layers with namespace and priority; link followed; cycle bounded; only the changed definition differs; out-of-range refused | as expected |
| U12 | Two slow callbacks and one failing callback; cold and warm start; cancellation; existing hook | Each callback recorded once per run; error rethrown unchanged; cold and warm samples with median and unit; cancellation reaps the process; conflict reported and instrumentation skipped | as expected |
| U13 | A and B fail together, each alone passes; budget 6; cancellation; plugin directory that does not exist | Candidates `plugin_a`, `plugin_b` with single results and removal verification; `budget_exhausted` with tested sets; `cancelled`; `baseline_invalid` | as expected |

## Troubleshooting paths without caller-written Lua

1. Key mapping does nothing: `debug_get_environment`, `debug_inspect_keymap`,
   `debug_inspect_lsp` (covered by
   `test_debug_inspect_keymap_reports_buffer_local_override`).
2. A save runs something twice: `debug_inspect_autocmd`, `debug_trace`,
   `debug_profile` in an experiment (covered by
   `test_debug_trace_records_observed_events_only` and
   `test_debug_profile_measures_startup_callbacks_and_lua`).
3. Two plugins only fail together: `debug_inspect_plugin`, `debug_sandbox`,
   `debug_bisect_plugins` (covered by
   `test_debug_bisect_finds_pairwise_conflict`).

## Observed limits

- `nvim_get_option_info2` reports no line for values set through `vim.opt`;
  the origin then shows the script and line 0, and `known` reflects whether
  the script was resolved.
- `get_captures_at_pos` returns nothing in an instance started with `-u NONE`
  and without the treesitter highlighter; the probes iterate the highlights
  query themselves.
- `:checkhealth` runs asynchronously; the probe waits for the report buffer
  to become read-only (at most 10 seconds).
- With a busy start-up configuration the RPC socket may already accept
  connections while the entry file is still running; the socket wait, RPC
  connect and handshake share one unified 10-second deadline and the
  instance is cleaned up when it expires.
- Read-only treesitter and highlight probes never create a parser: they only
  report a parser already attached through the active highlighter; otherwise
  they return `available: false`, `source: "unknown"` and a basis. Parser
  creation and parsing happen only in experiment instances.
- `debug_inspect_lsp` with `log_tail` reads at most the last 64 KiB of the
  LSP log file and reports truncation in warnings.

## Review follow-up (2026-12-15)

All 18 review findings were addressed. Regression tests were added or updated
for every finding; the commands above were re-run after the changes.

| Finding | Resolution | Regression evidence |
| --- | --- | --- |
| F01 | Plugin names are validated as safe single components and duplicates rejected; copy destinations are server-generated IDs and verified inside the private root; runtime paths are passed as a structured JSON environment list instead of an Ex command | `test_plan_rejects_invalid_and_duplicate_plugin_names`, `test_copy_destination_must_stay_inside_private_root`, `test_debug_sandbox_rejects_path_like_plugin_names_and_special_dirs` |
| F02 | Confirmation is bound to `plan.trust_digest` (entry, plugins, dependencies); bisect start and health check require a matching confirmed digest or a new confirmation when the configuration changes | `test_plan_trust_digest_binds_plugins_and_dependencies`, `test_debug_bisect_requires_confirmation_when_configuration_changes` |
| F03 | `#[instrument(skip_all)]` on client Lua methods, `exec_lua` and all debug tools; payloads are never span fields | `test_execute_lua_spans_never_record_the_payload` (sentinel assertion) |
| F04 | Compare rejects identical experiment IDs before locking; reverse concurrent compares keep stable lock order | `test_debug_sandbox_compare_rejects_same_experiment_without_deadlock` |
| F05 | Separate frozen retention timer (`retention_ms`, default 60 s); whitelisted valid events; event data truncated; clear failures reported; disconnect/replacement clears traces in every session | `test_debug_trace_stop_retention_invalid_events_and_truncated_data`, `test_debug_trace_is_cleared_on_disconnect_across_sessions`, `test_reap_removes_closed_sandboxes_and_expired_traces_after_final_deadline` |
| F06 | `destroy` keeps the child handle owned until reaped, so cancellation leaves it to `Drop` | `test_destroy_cancellation_when_exit_is_in_progress_reaps_child` |
| F07 | Read-only probes use only a parser already attached via `vim.treesitter.highlighter.active`; missing parser reports `unknown` and never creates one | `test_debug_inspect_treesitter_reports_missing_parser_and_language` (wraps `get_parser` and asserts zero calls) |
| F08 | Bisect init records and checks plugin load errors; failures carry assertion identity, differing assertions make trials invalid, unstable baseline identity is inconclusive; `agree` compares every step status/result/message; `open` rejects paths outside the experiment directory | `test_debug_bisect_reports_plugin_load_errors_as_invalid`, `test_unstable_baseline_failure_identity_is_inconclusive`, `test_different_failure_assertion_is_not_accepted_as_the_same_fault`, `test_runs_agree_compares_every_step_result_and_message`, `test_debug_replay_open_rejects_files_outside_the_experiment` |
| F09 | One `ConnectionRecord` holds client, target and generation and is replaced atomically; removal checks generation; table guards are released before await; shared-connection disconnect clears traces across all sessions; `stop_traces_on_client` runs before replacement/disconnect | `test_connection_record_is_replaced_atomically_and_removed_by_generation`, `test_disconnect_detaches_traces_in_every_live_session`, `test_debug_trace_is_cleared_on_disconnect_across_sessions` |
| F10 | Every debug response (outer fields, warnings, diffs) is bounded to 64 KiB with truncation markers; paging accounts for full envelope size; LSP log tail read on demand; mapping candidate limit warns | `test_paged_envelope_counts_outer_fields_and_truncated_warnings`, `test_fit_envelope_bounds_every_response_shape`, `test_debug_inspect_lsp_reads_only_the_log_tail`, `test_debug_inspect_keymap_reports_candidate_limit_warning` |
| F11 | Callback statistics keyed by registration ID, actual fired event and definition; plugin attribution for callbacks and start-up with `unknown` fallback; warm seed failure re-labels samples cold with a warning | `test_instrumentation_keeps_same_function_registrations_separate`, `test_debug_profile_attributes_callbacks_to_plugins`, `test_debug_profile_measures_startup_callbacks_and_lua` |
| F12 | Snapshots record `collection_started_at` and `collected_at`; budget covers label and all retained fields; traces and closed sandboxes have final deletion deadlines | `test_snapshot_window_and_budget_include_label`, `test_reap_removes_closed_sandboxes_and_expired_traces_after_final_deadline` |
| F13 | Manager load flag distinguishes missing/`false`/real values and is reported separately from module cache; status adds `module_cached`; verified against upstream lazy.nvim commit | `test_debug_inspect_plugin_reports_lazy_sample_states`, `test_debug_inspect_plugin_reads_real_lazy_nvim_tables` |
| F14 | Bisect jobs keep their `JoinHandle`; cancellation uses a watch channel checked during sandbox creation and steps; session `shutdown`/`Drop` cancels and aborts jobs; HTTP session close releases sandboxes | `test_http_session_close_releases_sandbox_and_bisect_jobs`, `test_debug_bisect_budget_cancellation_and_unfilterable_config` |
| F15 | Shared idempotent sandbox close/cleanup helper; deduplicated snapshot collection/error normalization; no stray `task.md` in the tree | `test_reap_idle_is_idempotent`, `test_reap_removes_closed_sandboxes_and_expired_traces_after_final_deadline` |
| F16 | Tests record actual PIDs and private roots, assert the detector sees a live child and its exit, and report detection failures instead of treating them as zero | `test_debug_sandbox_modes_are_isolated_and_recyclable`, `test_debug_sandbox_cancellation_reaps_the_child` |
| F17 | AE1–AE3 use fixtures and purely structured MCP requests (no Lua code strings in requests) | see structured acceptance table below |
| F18 | Tool reference, descriptions and this record updated; unified 10 s start-up deadline; Markdown lint/pre-commit unavailable and recorded | this document and `docs/tools.md` |

### Structured acceptance evidence (AE1–AE3)

| Acceptance | Input (fixtures, no Lua in requests) | Expected | Actual | Test |
| --- | --- | --- | --- | --- |
| AE1 | `debug/ae1/local` fixture (`main.go` with global + buffer-local `gd`); `cursor_position` → `debug_inspect_keymap` → `debug_inspect_lsp`; `debug/ae1/global` fixture for restored state | Effective scope is `buffer:...main.go`, both definitions kept, no LSP client reported, global effective after removal, window unchanged | as expected | `test_debug_inspect_keymap_reports_buffer_local_override` |
| AE2 | `debug/ae2` fixture with two registered `BufWritePre` callbacks plus one failing callback; steps: `trigger BufWritePre`; `debug_profile` measures callbacks | Each registration counted once per run with its actual event; error rethrown; stop/expiry reporting | as expected | `test_debug_profile_measures_startup_callbacks_and_lua`, `test_instrumentation_keeps_same_function_registrations_separate` |
| AE3 | `debug/plugins/bisect` fixtures (A+B change `tabstop` only together); structured assert on `option tabstop == 8`; `debug_bisect_plugins` start | Candidates `plugin_a`, `plugin_b`, single results `pass`, removal verification passes | as expected | `test_debug_bisect_finds_pairwise_conflict`, `test_debug_bisect_budget_cancellation_and_unfilterable_config` |

Replay steps (`REPLAY_STEPS`), profile steps (`PROFILE_STEPS`) and bisect steps
(`BISECT_STEPS`) in `experiment_tests.rs` now use only fixture-provided
behavior and structured probe assertions; none contain `lua` or `command`
strings.
