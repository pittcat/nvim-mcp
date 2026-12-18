# Neovim Live and Lua Debugging P0–P1 Acceptance Report

Candidate version: implementation in progress (baseline commit `03a436a`). This
report is updated after each unit; only rows with current-state evidence count.
The plan itself is not edited.

## Environment and baseline

| Item | Recorded value |
| --- | --- |
| Baseline commit | `03a436a` (`feat(debug): add sandbox ownership records and restart orphan recovery`) |
| Pre-existing workspace diff | Untracked `task.md` and `docs/plans/2026-12-18-2323-feat-neovim-live-lua-debugging-plan.md` (kept untouched) |
| OS / arch | macOS 24.6.0 arm64 (darwin) |
| Rust toolchain | `cargo 1.100.1 (3acc79c0f 2026-11-05)` |
| Neovim | `NVIM v0.13.0`, Build type Release, LuaJIT `2.1.1795877850` |
| Nix / StyLua / pre-commit | `nix`: not installed in this environment; `stylua`: `/opt/homebrew/bin/stylua`; `pre-commit`: not installed (`IN_NIX_SHELL` unset) |
| OSV | Not installed locally; feasibility unit records what could be executed |
| Test isolation | Every Neovim target is a fresh process with private socket/cwd; stdio MCP server spawned from the built binary |

Baseline targeted tests executed before edits: `cargo check --tests` and the
existing tool documentation/identifier unit tests (`server::tools::tests`),
`tests/live_ui.rs`, plus the separate test files listed below as they are added.

## Scenario matrix (all 62 plan scenarios)

Status meanings follow the plan: `PASS` requires matching expected/actual with
accessible evidence; `FAIL` keeps the first error and minimal repro; `BLOCKED`
names the missing environment or independent evaluator; `NOT RUN` has no
execution evidence yet.

### U1 Session ownership and consent

| Scenario | Status | Candidate | Entry / Evidence | Expected / Observed | Cleanup |
| --- | --- | --- | --- | --- | --- |
| S01 | PASS | U1 working tree | `cargo test --test debug_session -- --test-threads=1 s01_ambiguous_same_directory_targets_get_no_collector`; `tests/debug_session.rs` | Two instances in one directory with no unique connection return target-ambiguous; both target-side status texts report `capture: none`; explicit selection activates only target A | Both targets killed by test guards; session closed |
| S02 | PASS | U1 working tree | `cargo test --test debug_session -- --test-threads=1 s02_minimal_scopes_are_scoped_to_the_target` | Minimal grant exposes only `["errors","events"]` on target A; `variables` refused as `unsupported_capability`; second collector refused as busy; stop/status/clear lifecycle and idempotency match | Stop cleanup `confirmed`, target status `capture: none`; process preserved |
| S03 | PASS | U1 working tree | `cargo test --test debug_session -- --test-threads=1 s03_refusals_are_distinguishable_and_leave_no_session` | Deny, timeout, missing plugin (`plugin_missing`), old plugin (`plugin_incompatible`), and forged approval fields are distinct; every failure leaves no target owner; genuine approval succeeds afterward | Every refusal releases reservation; target process preserved |
| S04 | PASS | U1 working tree | `cargo test --test debug_session -- --test-threads=1 s04_two_clients_contend_and_cannot_read_each_other` | Two independent MCP clients contend for one target: second start is busy, and status/stop/clear with the first session id fail with `unknown_session`; owner session remains active and stops cleanly | First session stop cleanup `confirmed`; both MCP clients closed |
| S05 | PASS | U1 working tree | `cargo test --test debug_session -- --test-threads=1 s05_activation_failure_rolls_back_and_keeps_existing_ui_grant` | Controlled activation failure after reservation/approval returns `collector_install_failed`, rolls back target owner and dedicated channel; pre-existing `debug_ui` observe handle still returns target lines; next capture starts normally | Rolled-back owner absent; old UI grant preserved; session closed |

Additional U1 evidence: `local_commands_stop_and_revoke_the_active_capture` passes
(`:NvimMcpDebugStatus`, `:NvimMcpDebugStop`, `:NvimMcpDebugRevoke`); regression
checks `tests/live_ui.rs` (2 passed) and `server::tools::tests` (5 passed)
remain green.

### U2 Lua and DAP feasibility

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| P01 | PASS | `cargo test --test debug_probe -- --test-threads=1`; `docs/reports/lua-debug-probe.md`; `tests/debug_probe.rs` | Sync/delayed/scheduled/coroutine/tail expected counts, lines, frames and locals recorded; sync line 31, delayed loop line 4, scheduled line 39, coroutine explicit + inherited 1 hit, tail local depth=1/frame caller missing | Disposable processes exited; no shared target |
| P02 | PASS | same | External hook function/mask l/count 2 preserved, callback fired, collector hits 0; own remove restored nil/0 hits; replacement reported hook_replaced and preserved new hook/mask/count/callback | Disposable process exited |
| P03 | PASS | same | OSV vendored commit `1af6ffb9`: attach/initialize, breakpoint line 72, stack source fixture, Locals width=3, next 73, stepIn 67, stepOut 74, continue done:6, disconnect success and hook none | OSV stop + disposable target killed |
| P04 | PASS | same | While paused: DAP threads 397µs, normal RPC 410µs, independent edit 758µs; three independent channels | Paused target released by disconnect and processes exited |
| P05 | PASS | same | Abrupt client drop 755µs, graceful disconnect 952µs, watchdog drop 915µs; target PID alive and editable within 5 s; pending trigger completed done:6 | OSV stopped and targets killed; strong kill only cleanup |
| P06 | PASS | same | 5 raw samples per group with 2 warmup: off median 0.1404/0.141 ms, on_hot 0.0310/0.031 ms with 9 events, on_flush 1.9958/1.996 ms with 40009 events; jit.flush supported | Disposable process exited |

### U3 Filtered capture and error evidence

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| C01 | PASS | `cargo test --test debug_capture -- --test-threads=1`; `tests/debug_capture.rs::c01_transient_float_open_and_close_events_keep_same_winid` | Three scheduled float cycles end with 0 open floats; WinNew/WinClosed events carry the same three winids; authorized UI frame present and final lines lack the transient content; queue limits 512 entries / 512 KiB | Disposable target killed; capture/session closed |
| C02 | PASS | `tests/debug_capture.rs::c02_selected_and_recursive_mappings_stay_filtered_and_unknown_source` | Real PTY input records selected-action and recursive-action with source `unknown`, `selected` and `recursive_unresolved`; programmatic feedkeys injects no synthetic/raw key event; no raw key or typed text fields exist | Disposable PTY target killed |
| C03 | PASS | `tests/debug_capture.rs::c03_raw_typed_text_is_never_collected_or_returned` | Unique fake secret typed in insert, command-line, terminal, paste and prompt contexts; target queue, status/stop/clear responses and server log contain no secret or 8-char fragments; unauthorized UI field is null | Temp files/processes removed |
| C04 | PASS | `tests/debug_capture.rs::c04_error_evidence_is_incremental_and_marks_coverage_limits` | Pre-start error excluded; repeated visible error counted 2; scheduled async error captured; caught silent exception produces no visible error and coverage limitation documents caught exceptions | Disposable target killed |
| C05 | PASS | `tests/debug_capture.rs::c05_collector_faults_and_message_clear_report_gaps_without_breaking_user_actions` | Injected events/keys callback faults produce `collector_error` gaps while user autocmd and mapping still run; message history clear produces `message_history_reset` gap and later error still captured | Disposable target killed |

### U4 Timeline, wait and markers

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| T01 | PASS | `cargo test --test debug_timeline -- --test-threads=1`; `tests/debug_timeline.rs::t01_marks_before_during_and_after_wait_are_located_by_cursor` | Local mark before wait, concurrent during wait, timeout then mark after wait; same `after` cursor finds correct marker each time; Agent mark origin `agent` distinct from local origin `local` | Disposable target/driver sessions closed |
| T02 | PASS | `tests/debug_timeline.rs::t02_cancel_timeout_and_duplicate_read_do_not_stop_collection` | Client-cancelled wait, empty wait timeout (returns last cursor, state recording) and duplicate read return stable sequence; subsequent mark still collected | Disposable processes closed |
| T03 | PASS | `tests/debug_timeline.rs::t03_capacity_eviction_truncation_and_stale_cursor`; unit `timeline_truncates_oversized_entry_and_caps_bytes` | 600 target events overflow 512 queue with dropped count and byte cap; measured events flush past 2000 Rust cap with eviction reported ≤ 4 MiB; stale cursor returns `evicted` with available range; oversized error line truncated (≤2048) and summary ≤4096 bytes | Disposable processes closed |
| T04 | PASS | `tests/debug_timeline.rs::t04_pagination_upper_bound_filter_binding_and_around_event`; unit `cursor_keeps_old_upper_bound_and_rejects_filter_or_session_changes` | Page 1 cursor retains upper bound while a new mark arrives; pages strictly advance covering 5 bound events; cursor with different filter returns `cursor_filter_mismatch`; `around_event` returns bounded context; limit clamped to 100 | Disposable processes closed |
| T05 | PASS | `tests/debug_timeline.rs::t05_error_and_marker_use_receive_order_without_causal_edges` | Simultaneous error+marker return in receive-sequence order; second wait with first cursor gets the other item; no synthesized causal edge fields | Disposable processes closed |
| T06 | PASS | `tests/debug_timeline.rs::t06_normal_stop_keeps_frozen_copy_readable_and_clear_refuses_reads`; unit `controlled_clock_read_deadline_takes_smaller_of_grace_and_authorization` | Normal stop freezes and retains marker readable with `retained_until`; clear makes reads fail (`session_closed`); independent target edit still works; controlled-clock test verifies read deadline = min(remaining authorization, 60000) and refusal after expiry | Disposable processes closed |

### U5 Cleanup and performance

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| L01 | NOT RUN | — | — |
| L02 | NOT RUN | — | — |
| L03 | NOT RUN | — | — |
| L04 | NOT RUN | — | — |
| L05 | NOT RUN | — | — |

### U6 P0 installed workflows

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| A01 | NOT RUN | — | — |
| A02 | NOT RUN | — | — |
| A03 | NOT RUN | — | — |
| A04 | NOT RUN | — | — |

### U7 Lua call tracing and source identity

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| F01 | NOT RUN | — | — |
| F02 | NOT RUN | — | — |
| F03 | NOT RUN | — | — |
| F04 | NOT RUN | — | — |
| F05 | NOT RUN | — | — |

### U8 Non-blocking breakpoints and stack inspection

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| B01 | NOT RUN | — | — |
| B02 | NOT RUN | — | — |
| B03 | NOT RUN | — | — |
| B04 | NOT RUN | — | — |
| B05 | NOT RUN | — | — |
| B06 | NOT RUN | — | — |

### U9 Replay draft and regression proof

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| V01 | NOT RUN | — | — |
| V02 | NOT RUN | — | — |
| V03 | NOT RUN | — | — |
| V04 | NOT RUN | — | — |
| V05 | NOT RUN | — | — |

### U10 SSH remote backend

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| H01 | NOT RUN | — | — |
| H02 | NOT RUN | — | — |
| H03 | NOT RUN | — | — |
| H04 | NOT RUN | — | — |
| H05 | NOT RUN | — | — |

### U11 Skill packaging and upgrade

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| K01 | NOT RUN | — | — |
| K02 | NOT RUN | — | — |
| K03 | NOT RUN | — | — |
| K04 | NOT RUN | — | — |
| K05 | NOT RUN | — | — |

### U12 Independent blind evaluation

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| O01 | NOT RUN | — | — |
| O02 | NOT RUN | — | — |
| O03 | NOT RUN | — | — |
| O04 | NOT RUN | — | — |
| O05 | NOT RUN | — | — |

## Requirements and acceptance examples

| Requirement | Units | Status | Evidence / gap |
| --- | --- | --- | --- |
| R1 | U1 | IN PROGRESS | S01–S05 evidence exists; full scope authorization continues in U3/U8 |
| R2 | U3 | PASS | Event/key capture in `recorder.lua`: Win/mode events, approved normal-mode mappings resolved from pre-mapping typed stream, source unknown, unresolved/recursive marked; C01–C02 evidence |
| R3 | U3, U4 | PASS | C01/C04/C05 event/error evidence with gaps/limits; T01–T06 merged timeline with source/receive sequence, ordering, paging, truncation and coverage limits |
| R4 | U4 | PASS | T01–T02 marker/wait/cursor lifecycle plus local `:NvimMcpDebugMark`/Stop commands; waits return last cursor on timeout without stopping capture |
| R5 | U4, U5 | IN PROGRESS | Summary→page read, official shape, eviction/stale cursor and gap distinctions in T03–T06; lifecycle/performance evidence lands in U5 |
| R6 | U1, U3, U8 | IN PROGRESS | U3 C03 secret scan across queue/responses/log clean; variable white-list/redaction pending U8 |
| R7 | U1, U5, U10 | NOT RUN | U1 local revoke/disconnect paths partly covered; lifecycle/SSH pending |
| R8 | U2 | PASS | P01–P06 evidence in `docs/reports/lua-debug-probe.md`: built-in hook supported with JIT flush requirement; OSV attach/steps/pause probes supported for P2 research; no production pause endpoint |
| R9 | U7 | NOT RUN | — |
| R10 | U8 | NOT RUN | — |
| R11 | U7, U8, U9 | NOT RUN | — |
| R12 | U9 | NOT RUN | — |
| R13 | U9 | NOT RUN | — |
| R14 | U10 | NOT RUN | — |
| R15 | U6, U11 | NOT RUN | — |
| R16 | U6, U12 | NOT RUN | — |
| AE1 | U3, U4, U6 | IN PROGRESS | C01 transient float events and T01/T02/T05 marker/wait evidence; installed workflow + blind evaluation lands in U6 |
| AE2 | U1, U5 | NOT RUN | U1 revoke/deny basics present; full cached-frame and reconnect checks pending U5 |
| AE3 | U7, U8 | NOT RUN | — |
| AE4 | U9 | NOT RUN | — |
| AE5 | U10 | NOT RUN | — |
| AE6 | U6, U11 | NOT RUN | — |

## Unit status

| Unit | Status | Notes |
| --- | --- | --- |
| U1 | PASS | Implemented `recording.rs` session lifecycle/consent, target-side reservation/commands (`ui.lua`, `init.lua`), `debug_session` start/status/stop/clear tool schema/docs, routing and tests. |
| U2 | PASS | Implemented `tests/debug_probe.rs`, `src/testdata/debug/runtime/probe.lua`, vendored fixed OSV fixture and `docs/reports/lua-debug-probe.md`; all P01–P06 executed on disposable processes. |
| U3 | PASS | Implemented target recorder (`recorder.lua`), transient fixture, filtered keys/events/errors/UI attach, incremental Rust pull and background ownership monitor; C01–C05 tests pass and U1 regression passes. |
| U4 | PASS | Added `timeline.rs`, wait/mark/read actions, local `:NvimMcpDebugMark`, bounded cursors/filters, eviction/around-event handling, unit tests and T01–T06 integration tests; U1/U3 regressions pass. |
| U5 | NOT RUN | — |
| U6 | NOT RUN | — |
| U7 | NOT RUN | — |
| U8 | NOT RUN | — |
| U9 | NOT RUN | — |
| U10 | NOT RUN | — |
| U11 | NOT RUN | — |
| U12 | NOT RUN | — |

## Skills matrix status

| Skill | P0/P1 status | Evidence |
| --- | --- | --- |
| nvim-mcp | NOT RUN | — |
| nvim-debug | NOT RUN | — |
| nvim-plugin-dev | NOT RUN | — |
| nvim-config-fix | NOT RUN | — |
| nvim-performance | NOT RUN | — |
| nvim-lsp-debug | NOT RUN | — |
| nvim-context | NOT RUN | — |
| generate-safe-nvim-lua | NOT RUN | — |
| rewrite-unsafe-nvim-lua | NOT RUN | — |

## Cross-stage gates

| Gate | Status | Evidence |
| --- | --- | --- |
| Fast feedback (`./scripts/run-test.sh -- --skip=integration_tests`) | NOT RUN | — |
| Prototype (`cargo test --test debug_probe`) | NOT RUN | — |
| P0 protocol suites | NOT RUN | U1 `debug_session` suite added; U3–U5 pending |
| P1 runtime suites | NOT RUN | — |
| Remote (`scripts/check-ssh-debug.sh`) | NOT RUN | — |
| Load (`cargo test --release --test debug_overhead -- --test-threads=1`) | NOT RUN | — |
| Distribution (`skills_catalog`, `skills_cli`, `skills_install`, package script) | NOT RUN | — |
| Behavior (`live_debug_eval.py`, `live_debug_oracle.py`) | NOT RUN | — |
| Full suite (`./scripts/run-test.sh --no-fail-fast -- --show-output`) | NOT RUN | — |
| Quality (`cargo fmt --check`, clippy `-D warnings`, pre-commit) | NOT RUN | — |

## Defects

| ID | Severity | Requirement / scenario | Root cause | Fix | Regression | Status |
| --- | --- | --- | --- | --- | --- | --- |
| D-001 | High | U1/S05 | `PLUGIN_CALL_LUA` called `table.unpack` on LuaJIT when a plugin method had two arguments, breaking `capture_release` (rollback/stop cleanup). | Use `table.unpack or unpack`. | U1 `debug_session` suite (all cleanup confirmed). | CLOSED |
| D-002 | Medium | U3/C04, C05 | Empty message history split into one empty line causing a false reset baseline, and scheduled callback errors were not recognized. | Use `trimempty=true`, include `vim.<name> callback:` error pattern; tested repeat/async/clear cases. | C04, C05. | CLOSED |
| D-003 | High | U2/P06, U7/U8 | LuaJIT compiled traces skip line-hook events (9 vs 40009 events), which would silently miss hot-loop breakpoints/traces. | Recorded in U2 report; production hook must flush JIT when installing (U7/U8). | U2 P06 raw samples. | OPEN (tracked for U7) |
| D-004 | Medium | U3/C02 | `vim.on_key` delivers post-mapping key, and programmatic input has an empty pre-mapping stream; matching raw key would misattribute synthetic input. | Match pre-mapping `typed` only; drop synthetic input; mark recursive mappings unresolved. | C02 PTY + injection test. | CLOSED |

## P2 boundary

Interactive DAP, conditional breakpoints, watch expressions and multi-language
debugging remain out of scope. No production pause endpoint is exposed.
