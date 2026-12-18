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
| L01 | PASS | `cargo test --test debug_lifecycle -- --test-threads=1 l01` (`tests/debug_lifecycle.rs`) | Revocation during pending wait, frozen page read and pending read returns `authorization_revoked`/`authorization_invalidated` within 1 second with no cached marker in the response |
| L02 | PASS | `cargo test --test debug_lifecycle -- --test-threads=1 l02` | Independent observer sees target resources released after graceful MCP exit, connection replacement, disconnect and forced MCP kill (forced kill lease cleanup within 12 s); working target process remains alive |
| L03 | PASS | `cargo test --test debug_lifecycle -- --test-threads=1 l03`; raw output `U5_L03` | 100 start/stop cycles left user autocmd, hook, UI size, buffer, modified flag and resource counts identical to baseline; MCP RSS median 26672→29232 KiB (+2.5 MiB) and Neovim 13120→14192 KiB (+1.0 MiB), below 10 MiB each |
| L04 | PASS | `cargo test --test debug_lifecycle -- --test-threads=1 l04` | Forced 1300 ms target release delay made stop wait ~1 s and return `cleanup.status=pending` with a not-confirmed warning; new session activated cleanly after fault clear and old session stayed pending (late receipt never changed it) |
| L05 | PASS | `cargo test --test debug_overhead l05_performance` (debug pass); raw `U5_L05_LATENCY`; `cargo test --test debug_overhead l05_overflow` (60.7 s, raw `U5_L05_OVERFLOW`) | Event capture median p95 delta 0.184 ms and allowlisted shortcut delta 0.319 ms on the current candidate (both ≤5 ms; earlier pre-U7 sample 0.025/0.130 ms); idle groups captured 0 events and 0 drops with 0–96 KiB RSS deltas. 60 s overload: target source/retained/consumed/dropped equation and Rust receive/retained/evicted equation held, queue ≤512 entries/512 KiB, timeline retained 2000 entries with 303152 evicted, MCP/Neovim RSS growth below budget |

### U6 P0 installed workflows

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| A01 | PASS | `python3 tests/live_debug_eval.py` (A01); `cargo test --test skills_catalog --test skills_install --test skills_cli` | Clean install into path with spaces/Chinese creates nine entries and no shared skill; old `nvim-debug` conflict blocked writes, `--force --dry-run` wrote nothing, `--force` upgraded and preserved user notes; installed `references/live-debug.md` resolves, JSON examples validate against real `tools/list` schema |
| A02 | BLOCKED | `python3 tests/live_debug_eval.py` (A02) — scripted installed workflow passed; `A02_RESULT` | Real disposable target + MCP session recorded WinNew/WinClosed for winid 1001 at receive seq 1/2 and local marker at seq 3, reported caller unknown because the requested scopes were events/errors only and no call attribution was granted, cleanup confirmed. Independent new-Agent audit required by plan is not available in this session; scripted run does not substitute |
| A03 | BLOCKED | `python3 tests/live_debug_eval.py` (A03) — scripted refusal branches passed; `A03_RESULT` | Real tool calls distinguish `authorization_denied`, `authorization_timeout`, `plugin_missing` and forged approval remains denied; every refusal leaves `capture: none`, genuine retry works, skill forbids `exec_lua` bypass. Independent evaluator audit unavailable; scripted run does not substitute |
| A04 | PASS | `python3 tests/live_debug_eval.py` (A04) — real PTY terminal prompt/revoke; `A04_RESULT` | PTY-hosted Neovim displayed target PID, `errors+events` capture scope, 30 s capture and 60 s read-only window; real `y` granted; `:NvimMcpDebugStatus` showed active handle/scopes, `:NvimMcpDebugRevoke` cleared to `capture: none`; MCP read after revoke returned `authorization_revoked` without evidence; target stayed responsive |

### U7 Lua call tracing and source identity

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| F01 | PASS | `cargo test --test debug_calls -- --test-threads=1 f01` (`tests/debug_calls.rs`) | Two autocmd callbacks registered on one event, only `CallsF01A` triggered; timeline contains one paired `call_enter`/`call_return` for `called` at its fixture linedefined, zero `not_called` events, non-negative duration; source identity included, `verified=false`, loaded version unverified |
| F02 | PASS | `cargo test --test debug_calls -- --test-threads=1 f02` | Nested recursion increased depth and paired returns; caught exception and tail call emitted `call_incomplete` without duration; no negative durations; tail target retained real source line and no fabricated parent correlation id; every enter ended once as return or incomplete |
| F03 | PASS | `cargo test --test debug_calls -- --test-threads=1 f03` | Same-name copy outside configured root produced zero call events; symlink resolved canonical `plugin_a/plugin.lua` with `symlink=true`; delayed file created/loaded after start resolved inside root; server sources summary contained no `plugin_b` identity |
| F04 | PASS | `cargo test --test debug_calls -- --test-threads=1 f04` | File changed after load/observation reported `modified_after_observation`/`changed_since_capture_start`, `verified=false`, no auto patch (loaded chunk still returned 1 and disk kept edited content); dynamic string chunk counted with no file identity; suspended coroutine reported `coroutine_threads`, per-thread limit, and got `call_incomplete` on stop; JIT flush reported |
| F05 | PASS | `cargo test --test debug_calls -- --test-threads=1 f05` | Pre-existing hook caused `hook_conflict`, left original hook/mask/count/hits untouched and no target owner; mid-session replacement reported `coverage_gap` reason `hook_replaced` and `coverage.calls.hook_state=replaced`; stop preserved replacement hook with mask `l`, count 2 and continued hits |

Additional U7 evidence: `cargo test --test debug_overhead l07` passes with
directed call-tracing median p95 delta `0.461 ms` (budget 15 ms), zero target
drops and zero evictions across five 1,000-action rounds; raw output
`U7_L07_LATENCY`. After U7 the U5 latency suite was rerun on the same candidate:
event delta `0.184 ms`, allowlisted shortcut delta `0.319 ms`, zero drops.

### U8 Non-blocking breakpoints and stack inspection

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| B01 | PASS | `cargo test --test debug_snapshot_hits -- --test-threads=1 b01`; `tests/debug_snapshot_hits.rs` | Real Lua fixture set local width=0 and upvalue config at hit line; snapshot local `width=0`, local table `state.width=0` and upvalue `config.width=0` stayed frozen after target tables were immediately mutated to 999; independent buffer edit succeeded without Agent resume; default max_hits=1 auto-completed breakpoint (hit_count 1, active false) |
| B02 | PASS | `cargo test --test debug_snapshot_hits -- --test-threads=1 b02` | Five triggers with max_hits=3 produced exactly hits 1,2,3 and auto-completed; latest snapshot readable; delete returned removed=true and three more triggers produced zero new hits; clear removed remaining completed breakpoints |
| B03 | PASS | `cargo test --test debug_snapshot_hits -- --test-threads=1 b03` | Nested frame snapshot distinguished cyclic table (`cycle=true`), repeated reference (`repeated=true`), nil kind, 1000-byte string truncated with length, userdata without metatable invocation, same-name locals in separate frame refs (2 vs 1), and table with `__index`/`__tostring`/`__len`/`__pairs` copied raw with metamethod counter 0 |
| B04 | PASS | `cargo test --test debug_snapshot_hits -- --test-threads=1 b04` | Function declaration line rejected `non_executable_line`, line 99999 `line_out_of_range`, outside file `path_outside_scope`, hook replacement reported `hook_conflict` while preserving external hook; post-capture file change caused list `source_changed`/removal with warning, no hit for changed breakpoint, and new set rejected `source_changed` |
| B05 | PASS | `cargo test --test debug_snapshot_hits -- --test-threads=1 b05` | Requesting unauthorized field `hidden_value` refused `unauthorized_variable`, sensitive `password` refused `denied_variable`; authorized width=5 returned and target secret absent from snapshot; cross-frame ref refused `invalid_ref` without data; 17 hits retained 16, oldest returned `hit_evicted`, latest readable; local revoke made stack and timeline reads fail `authorization_revoked` with no cached secret; status closed |
| B06 | PASS | `cargo test --test debug_snapshot_hits -- --test-threads=1 b06`; `cargo test --test debug_overhead l08` | Deep 20-frame hit capped at 16 frames with `frame_limit` and `value_limit` reasons; high-frequency loop of 10,000 iterations produced exactly 3 hits with max_hits=3 and returned correct sum without pausing; capture-time exception and independent buffer edit succeeded; hook stayed `owned`. L08 snapshot edit-latency median p95 delta 0.507 ms (≤30 ms) and all-hit max 3.103 ms (<100 ms) across 20 rounds ×5 hits |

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
| R1 | U1, U5, U6 | IN PROGRESS | S01–S05, L01–L05 and scripted A02/A03 evidence; A02/A03 independent Agent audit blocked, full P1 snapshot scope pending U8 |
| R2 | U3 | PASS | Event/key capture in `recorder.lua`: Win/mode events, approved normal-mode mappings resolved from pre-mapping typed stream, source unknown, unresolved/recursive marked; C01–C02 evidence |
| R3 | U3, U4 | PASS | C01/C04/C05 event/error evidence with gaps/limits; T01–T06 merged timeline with source/receive sequence, ordering, paging, truncation and coverage limits |
| R4 | U4 | PASS | T01–T02 marker/wait/cursor lifecycle plus local `:NvimMcpDebugMark`/Stop commands; waits return last cursor on timeout without stopping capture |
| R5 | U4, U5 | PASS | Summary→page read, eviction/stale cursor, gaps in T03–T06; L01–L05 lifecycle/performance evidence, including 60 s overflow accounting and 100-cycle RSS bounds |
| R6 | U1, U3, U8 | PASS | C03 secret scan clean; B05 variable whitelist/deny list, unauthorized/denied/cross-frame/evicted/revoked refusals and zero secret leakage; B01 snapshot copies bounded and local revoke clears cached hits |
| R7 | U1, U5, U10 | IN PROGRESS | U1 local revoke/deny and U5 L01–L04 cleanup/revocation evidence; U10 SSH remote host verification pending |
| R8 | U2 | PASS | P01–P06 evidence in `docs/reports/lua-debug-probe.md`: built-in hook supported with JIT flush requirement; OSV attach/steps/pause probes supported for P2 research; no production pause endpoint |
| R9 | U7 | PASS | F01–F05 and L07: only configured file/roots traced, actual callbacks recorded, nested/recursive pairs, tail/exception incompletes without negative duration, locked/tail source identity, JIT flush and hook replacement; directed tracing p95 delta 0.461 ms ≤15 ms |
| R10 | U8 | PASS | B01–B06: non-blocking line hit auto-continues, frozen frames/locals/upvalues copied before mutation, bounded budgets enforced, target remains editable and no expression evaluation or metamethod invocation |
| R11 | U7, U8, U9 | IN PROGRESS | U7 F03/F04 canonical/symlink/delayed/modified/dynamic source identity; U8 B04 source_changed breakpoint rejection/removal and B03 raw frozen values; U9 replay proof and three-version source identity pending |
| R12 | U9 | NOT RUN | — |
| R13 | U9 | NOT RUN | — |
| R14 | U10 | NOT RUN | — |
| R15 | U6, U11 | IN PROGRESS | U6 installed shared live-debug reference, A01 upgrade and real PTY prompt evidence; full nine-skill matrix and package gates pending U11 |
| R16 | U6, U12 | BLOCKED | U6 scripted installed workflow and real PTY consent evidence; independent Agent/evaluator audit and U12 blind scoring require an isolated evaluation environment |
| AE1 | U3, U4, U6 | IN PROGRESS | C01 transient float events, T01/T02/T05 markers and A02 scripted installed workflow with winid/sequence/unknown-caller evidence; independent Agent audit blocked |
| AE2 | U1, U5, U6 | PASS | L01 revoke during wait/frozen reads returns no cached evidence within 1 s; L02–L04 cleanup/revocation; A04 real PTY local revoke returns `capture: none` and MCP read refused |
| AE3 | U7, U8 | PASS | B01 width=0 local/upvalue config frozen before immediate table mutation, B03 real source path/values and no metamethod invocation, B06 editable after hit and L08 p95 snapshot edit delta 0.507 ms |
| AE4 | U9 | NOT RUN | — |
| AE5 | U10 | NOT RUN | — |
| AE6 | U6, U11 | IN PROGRESS | A03 scripted refusal branches distinct and cleanup clean, A04 real prompt/revoke; independent evaluator and full U11 matrix pending |

## Unit status

| Unit | Status | Notes |
| --- | --- | --- |
| U1 | PASS | Implemented `recording.rs` session lifecycle/consent, target-side reservation/commands (`ui.lua`, `init.lua`), `debug_session` start/status/stop/clear tool schema/docs, routing and tests. |
| U2 | PASS | Implemented `tests/debug_probe.rs`, `src/testdata/debug/runtime/probe.lua`, vendored fixed OSV fixture and `docs/reports/lua-debug-probe.md`; all P01–P06 executed on disposable processes. |
| U3 | PASS | Implemented target recorder (`recorder.lua`), transient fixture, filtered keys/events/errors/UI attach, incremental Rust pull and background ownership monitor; C01–C05 tests pass and U1 regression passes. |
| U4 | PASS | Added `timeline.rs`, wait/mark/read actions, local `:NvimMcpDebugMark`, bounded cursors/filters, eviction/around-event handling, unit tests and T01–T06 integration tests; U1/U3 regressions pass. |
| U5 | PASS | L01–L05 lifecycle, forced cleanup, delayed RPC, 100-cycle RSS and 60 s overflow suites pass; dedicated nvim client task leak fixed; monitor pull cadence tightened for zero normal-load drops. |
| U6 | BLOCKED | A01 clean install/upgrade/schema and A04 real PTY prompt/revoke pass; shared live-debug and safety/UI guidance installed. A02/A03 scripted real-tool workflows pass but independent new-Agent audit is unavailable; scripted checks do not substitute. |
| U7 | PASS | Implemented `lua/nvim-mcp/runtime.lua` non-blocking call hook (JIT flush, per-thread stacks, tail/exception incompletes, hook conflict/replacement handling), `src/server/debug/source.rs` canonical path/symlink/load-unknown/modified/dynamic identity, recorder integration and F01–F05 + L07 tests; hook preservation and no-patch limits verified. |
| U8 | PASS | Implemented runtime line breakpoint hook and bounded raw value freezing, `breakpoint.rs`/`stack.rs` tools and source/path/budget checks, B01–B06 tests and L08 performance; non-blocking auto-continue, hit caps/eviction, revoked/expired refusals and hook preservation verified. |
| U9 | NOT RUN | — |
| U10 | NOT RUN | — |
| U11 | NOT RUN | — |
| U12 | NOT RUN | — |

## Skills matrix status

| Skill | P0/P1 status | Evidence |
| --- | --- | --- |
| nvim-mcp | IN PROGRESS | Live capture capability-check guidance added; independent Agent route audit pending |
| nvim-debug | BLOCKED | `references/live-debug.md` shipped and installed; A02/A03 scripted workflow evidence passes but independent evaluator audit missing; A04 real PTY prompt/revoke passes |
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
| P0 protocol suites | PASS | `cargo test --test debug_session --test debug_capture --test debug_timeline --test debug_lifecycle` passed (6+5+6+4 tests) in current workspace; U5 L01–L05 evidence recorded |
| P1 runtime suites | PARTIAL | `cargo test --test debug_calls` 5/5 passed (F01–F05), `tests/debug_snapshot_hits.rs` 6/6 passed (B01–B06), `debug_overhead::l07` and `l08` passed; U9 replay suite not yet run |
| Remote (`scripts/check-ssh-debug.sh`) | NOT RUN | — |
| Load (`cargo test --release --test debug_overhead -- --test-threads=1`) | NOT RUN | — |
| Distribution (`skills_catalog`, `skills_cli`, `skills_install`, package script) | NOT RUN | — |
| Behavior (`live_debug_eval.py`, `live_debug_oracle.py`) | PARTIAL | `python3 tests/live_debug_eval.py` 5/5 passed (A01, A02 scripted, A03 scripted, A04 real PTY); `live_debug_oracle.py` belongs to U12 and is NOT RUN |
| Full suite (`./scripts/run-test.sh --no-fail-fast -- --show-output`) | NOT RUN | — |
| Quality (`cargo fmt --check`, clippy `-D warnings`, pre-commit) | NOT RUN | — |

## Defects

| ID | Severity | Requirement / scenario | Root cause | Fix | Regression | Status |
| --- | --- | --- | --- | --- | --- | --- |
| D-001 | High | U1/S05 | `PLUGIN_CALL_LUA` called `table.unpack` on LuaJIT when a plugin method had two arguments, breaking `capture_release` (rollback/stop cleanup). | Use `table.unpack or unpack`. | U1 `debug_session` suite (all cleanup confirmed). | CLOSED |
| D-002 | Medium | U3/C04, C05 | Empty message history split into one empty line causing a false reset baseline, and scheduled callback errors were not recognized. | Use `trimempty=true`, include `vim.<name> callback:` error pattern; tested repeat/async/clear cases. | C04, C05. | CLOSED |
| D-003 | High | U2/P06, U7/U8 | LuaJIT compiled traces skip hook events (9 vs 40009 line events), which would silently miss hot-loop calls/breakpoints. | Production runtime calls `jit.flush()` at hook installation (and when upgrading to line hooks) and reports `flushed_jit` plus JIT cost in coverage limits. | `tests/debug_calls.rs::f04`, `tests/debug_snapshot_hits.rs::b06` (10,000-iteration hot loop hit exactly 3 with max_hits=3), `tests/debug_overhead.rs::l07/l08`. | CLOSED |
| D-004 | Medium | U3/C02 | `vim.on_key` delivers post-mapping key, and programmatic input has an empty pre-mapping stream; matching raw key would misattribute synthetic input. | Match pre-mapping `typed` only; drop synthetic input; mark recursive mappings unresolved. | C02 PTY + injection test. | CLOSED |
| D-005 | High | U5/L03 | Dedicated `NeovimClient` wrapped nvim-rs `io_handler` in a spawned task; aborting the outer task detached the inner RPC task and retained redraw buffers (~33 MiB after 100 cycles), and disconnect did not clear redraw buffers. | Store the raw `io_handler` `JoinHandle` in `NeovimConnection`, clear tracked buffers in disconnect, and release UI frame runtime on cleanup. | `tests/debug_lifecycle.rs::l03` (MCP RSS growth +2.5 MiB, Neovim +1.0 MiB, resources clean). | CLOSED |
| D-006 | Medium | U5/L05 | 100 ms target pull cadence could drop events in a normal 1000-action capture round (34 target drops observed) although the 512-entry queue limit is fixed. | Monitor pull ticks were reduced to 25 ms (status/heartbeat preserved at 1 s/2 s) and later supplemented by opportunistic drains. | `tests/debug_overhead.rs::l05_performance` (0 drops; current event p95 delta 0.184 ms, shortcut 0.319 ms) and `l07`. | CLOSED |
| D-007 | Medium | U7/L07 | Rapid scripted call-tracing actions generated two events per action and starved the dedicated monitor pull; 512-entry target queue dropped 490–896 events, and per-entry source re-canonicalization added ~25 ms server processing per pull. | Drain active capture queues over the idle shared connection after `exec_lua` returns (serialized by the recording lock), remove target-side deepcopy of returned records, cache source identity JSON per raw path, and skip C calls at the hook fast path. | `tests/debug_overhead.rs::l07` (0 drops, 0 evictions, p95 delta 0.461 ms); `tests/debug_calls.rs` F01–F05. | CLOSED |

## P2 boundary

Interactive DAP, conditional breakpoints, watch expressions and multi-language
debugging remain out of scope. No production pause endpoint is exposed.
