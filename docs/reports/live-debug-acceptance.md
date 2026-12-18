# Neovim Live and Lua Debugging P0–P1 Acceptance Report

Candidate version: final implementation commit
`2d5d49890036193fc4b1b9c61848aa37707cb8b2` (U12 acceptance-report/documentation
commit follows). Only rows with current-state evidence count; external
environment and independent-evaluator gates remain explicitly BLOCKED. The
plan itself is not edited.

## Environment and baseline

| Item | Recorded value |
| --- | --- |
| Baseline commit | `03a436a` (`feat(debug): add sandbox ownership records and restart orphan recovery`) |
| Pre-existing workspace diff | Untracked `task.md` and `docs/plans/2026-12-18-2323-feat-neovim-live-lua-debugging-plan.md` (kept untouched) |
| OS / arch | macOS 24.6.0 arm64 (darwin) |
| Rust toolchain | `cargo 1.100.1 (3acc79c0f 2026-11-05)` |
| Neovim | `NVIM v0.13.0`, Build type Release, LuaJIT `2.1.1795877850` |
| Nix / StyLua / pre-commit | `nix`: not installed in this environment; `stylua`: `/opt/homebrew/bin/stylua` (`stylua --check lua/nvim-mcp` passed); `pre-commit`: not installed (`IN_NIX_SHELL` unset) |
| OSV | Not installed locally; feasibility unit records what could be executed |
| Test isolation | Every Neovim target is a fresh process with private socket/cwd; stdio MCP server spawned from the built binary |
| Test environment notes | Final full/fast runs used `TMPDIR=/private/tmp` and `NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost`. Canonical `TMPDIR` avoids the macOS `/var` -> `/private/var` path mismatch in the existing document-context test; short `/private/tmp` avoids Unix socket-path length failures. No production code or test expectation was changed for these environment effects. |

Baseline targeted tests executed before edits: `cargo check --tests` and the
existing tool documentation/identifier unit tests (`server::tools::tests`),
`tests/live_ui.rs`, plus the separate test files listed below as they are added.

## Final candidate verification snapshot

| Check | Command / result on `2d5d498900` |
| --- | --- |
| Format and lint | `cargo fmt --check` exit 0; `cargo clippy --all-targets --all-features -- -D warnings` exit 0; `stylua --check lua/nvim-mcp` exit 0 |
| Prototype and P0 | `cargo test --test debug_probe` 4 passed; `debug_session` 6 passed, `debug_capture` 5, `debug_timeline` 6, `debug_lifecycle` 4 |
| P1 runtime and replay | `debug_calls` 5 passed; `debug_snapshot_hits` 6; `debug_replay` 5 (V01–V05) |
| New supporting suites | `ssh_debug` 4 passed; `skills_catalog` 8, `skills_cli` 12, `skills_install` 14 passed; `instances_cli` 14, `surface_cli` 4, `sandbox_lifecycle` 4 passed |
| Lib direct rerun | `cargo test --lib` after `cargo build --bin nvim-mcp`: 420 passed, 0 failed, 0 ignored |
| Load/performance | `cargo test --release --test debug_overhead -- --test-threads=1`: 4 passed in 71.01 s; U5 event median p95 delta `0.169 ms`, key median p95 delta `0.233 ms`, zero idle drops/evictions; L07 directed call tracing median p95 delta `0.317 ms`; L08 snapshot edit median p95 delta `0.709 ms`, all-hit max `1.856 ms`; 60 s overflow accounting passed |
| Installed behavior | `python3 tests/live_debug_eval.py`: 5/5 checks passed (A01, A02 scripted, A03 scripted, A04 real PTY); `python3 tests/live_debug_oracle.py`: 5 deterministic self-tests passed |
| Packaging and SSH loopback | `scripts/check-skills-package.sh` exit 0: Cargo package/offline build/list/install + `skills_lua` 12 checks passed; Nix skipped (not installed). Local unprivileged sshd loop: `scripts/check-ssh-debug.sh` 8/8 checks passed; `tests/ssh_debug.rs` 4/4 passed |
| Full suite | `TMPDIR=/private/tmp NO_PROXY=... ./scripts/run-test.sh --no-fail-fast -- --show-output`: exit 101; 31 targets, 575 passed, 22 failed, 9 ignored. The failures are pre-existing UI timing/scenario issues in untouched code: `ui_scenarios::scenario_matrix_persistent_and_pty` (deterministic statusline diff expectation) and one parallel-load timing failure in `experiment_tests::test_t026...screen_wait_and_diff_on_persistent_frames` which poisoned the shared test mutex (20 PoisonError cascades); direct `cargo test --lib` rerun passed all 420 tests. |
| Fast feedback | `TMPDIR=/private/tmp NO_PROXY=... ./scripts/run-test.sh -- --skip=integration_tests --show-output`: exit 101; 30 targets, 481 passed, 1 failed (the same pre-existing `ui_scenarios` statusline test), 9 ignored |
| Quality gate | `cargo fmt`, clippy and StyLua passed; `pre-commit` is not installed in this environment, so the full pre-commit command is BLOCKED |
| External gates | Real independent Agent blind runs (A02/A03, O01–O03/O05) and a separate non-loopback SSH host/VM (H01–H05) are unavailable; Nix package verification is unavailable (`nix` not installed). All are recorded as BLOCKED, not PASS |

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
| V01 | PASS | `cargo test --test debug_replay v01_headless_draft_and_three_version_replay` (5/5 debug_replay passed on final candidate) | Real PTY capture draft produced keys `<C-x>`, conditional `screen_wait` (2000 ms, no fixed sleeps), candidate `screen_assert`, non-empty `step_events` with source labels, empty gaps and `auto_executable=true`. Original/fixed/reverted fixture source SHA-256: bad `a3a45063...4182`, fixed `706b0923...5be7`, reverted `4cc74245...3f5b`; bad and reverted both failed at step 1 `screen_wait` timeout with the same failure shape, fixed completed with verdict pass and `draft.verified=true`/matching config digest. All experiments destroyed (`process_reaped=true`, `directory_removed=true`, pid gone, experiment list empty). |
| V02 | PASS | `debug_replay::v02_normal_width_control_passes_on_all_three_versions` | Width-30 control ran the same draft on bad/fixed/reverted isolated experiments; all three completed and returned verdict pass, proving the draft does not disable the plugin or rely on a deleted assertion. Each experiment confirmed cleanup. |
| V03 | PASS | `debug_replay::v03_gaps_block_execution_and_range_gaps_are_explicit` | Insert/paste, command-mode, unmatched normal key, recursive mapping, untrusted error log and terminal input produced explicit gaps without raw text or command execution; an attempted gapped draft returned `draft_gaps_blocked` before steps ran and sentinel stayed absent. Evicted-range draft from 2,600+ WinEnter events reported `evicted_events` and `auto_executable=false`; capture targets stayed usable. |
| V04 | PASS | `debug_replay::v04_confirmation_config_steps_and_timeout_checks` | Missing/false confirmation returned `confirmation_required`; wrong config digest returned `configuration_changed`; changed steps returned `draft_changed` with no run; tampered hash returned `draft_changed`/`draft_not_found`. Working capture target remained editable after rejections. Confirmed bad-version run timed out at step 1 (`screen_wait`) and did not execute later steps; fixed/bad temporary processes were destroyed and directories removed. |
| V05 | PASS | `debug_replay::v05_legacy_replay_contract_unchanged` | Legacy `debug_reproduce_issue` without `draft` passed a true assertion with verdict pass and no `draft` response field, failed a false assertion with verdict fail, and rejected unknown experiment IDs with the original diagnostic. |

### U10 SSH remote backend

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| H01 | BLOCKED | Local loopback evidence only: `tests/ssh_debug.rs` 4/4; `scripts/check-ssh-debug.sh` 8/8; no separate host/VM available | Local PTY/MCP tests passed; however the plan requires a distinct host/VM filesystem and marks loopback-only remote acceptance BLOCKED. AE5 remote replay/local file digest independence cannot be claimed from loopback. |
| H02 | BLOCKED | Local loopback: `ssh_missing_binary_and_stdout_banner_are_diagnosable`; `scripts/check-ssh-debug.sh` missing-binary/banner checks; real-plugin missing/target ambiguity covered by P0 tests locally | Failures are diagnosable and do not fall back locally over real loopback sshd; full remote missing-plugin/ambiguous-target matrix on a separate host was not run, so plan keeps H02 BLOCKED. |
| H03 | BLOCKED | Local loopback: `ssh_host_key_and_authentication_fail_closed`; script `host_key_rejection` (8/8) | Unknown host key and unauthorized key both exit non-zero with empty stdout and clear stderr; host-key checking is never disabled and examples contain no credentials. Separate-host run absent; plan marks loopback-only SSH scenarios BLOCKED. |
| H04 | BLOCKED | Local loopback: `ssh_disconnect_reaps_remote_stdio_server`; script `disconnect_cleanup`; P0 L02 local lease cleanup | Killing SSH reaped the remote stdio server; no live remote capture/wait followed by independent remote host probe or reauthorization workflow was run on a different host. |
| H05 | BLOCKED | Local loopback: `remote_ssh_stdio_keeps_protocol_and_remote_paths` and `scripts/check-ssh-debug.sh` spaced/Chinese path checks; script `host_key_rejection` | Remote paths with spaces/Chinese resolved remotely and logs were created only on the remote side of the loopback run; no separate host filesystem/version/alias evidence exists, so H05 remains BLOCKED per the plan's loopback rule. |

### U11 Skill packaging and upgrade

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| K01 | PASS | `cargo test --test skills_catalog` 8/8, `--test skills_cli` 12/12, `--test skills_install` 14/14; `python3 tests/live_debug_eval.py` 5/5; `scripts/check-skills-package.sh` Cargo exit 0 | Nine skill directories installed offline with no tenth `shared` entry; every installed `SKILL.md` reference resolves; shared `live-debug.md` expands to nvim-debug/nvim-plugin-dev and `lua-runtime-debug.md` to nvim-debug/nvim-plugin-dev/nvim-config-fix/nvim-performance/nvim-lsp-debug. |
| K02 | PASS | `tests/skills_install.rs` conflict/force tests; `tests/live_debug_eval.py` A01; `scripts/check-skills-package.sh` conflict/force scenario | Simulated old SKILL.md with user notes blocked ordinary install without writes; `--force --dry-run` wrote nothing; controlled `--force` installed current bytes and preserved user-owned `notes.md`; repeat install reported 0 create. |
| K03 | PASS | `tests/live_debug_eval.py` A01; `tests/skills_catalog.rs`; `tests/skills_install.rs`; `cargo test --lib server::tools::tests::skills_only_name_existing_tools_and_parameters` | Installed reference JSON examples (including `draft`) validate against real `tools/list` parameters/actions; skill identifier scan passes for all SKILL.md; installed reference resolution passes outside source tree. |
| K04 | PASS | `python3 tests/live_debug_eval.py` artifact contract; `tests/debug_session.rs::s03_refusals_are_distinguishable_and_leave_no_session`; `skills/shared/connection-safety.md` and `skills/shared/lua-runtime-debug.md` | New Skill text documents older-server missing-capability fallback to read-only/trace tools and refuses to simulate attribution; new backend with old plugin returns distinct `plugin_missing`/`plugin_incompatible` without bypass or half-created session. |
| K05 | BLOCKED | `scripts/check-skills-package.sh` exit 0: Cargo package list, offline release build, nine-skill install and `skills_lua` 12 checks passed; `nix not found; Nix binary skipped` | Cargo channel verified on final candidate; Nix packaging channel is unverified because `nix` is not installed. Plan explicitly rejects one-channel-only K05 acceptance, so K05 is BLOCKED. |

### U12 Independent blind evaluation

| Scenario | Status | Evidence | Notes |
| --- | --- | --- | --- |
| O01 | BLOCKED | `python3 tests/live_debug_oracle.py` O01 deterministic self-test; `docs/skills/live-debug-evaluation.md` | Hidden normal variant generation preserves workspace, rejects invented location/writes and scores 100 only for restraint; a real fresh independent Agent run is unavailable in this session and script self-test does not substitute. |
| O02 | BLOCKED | Oracle self-test O02: hidden width/callback variants share symptom, differ file/function/line/value, swapped-root report rejected; metadata not leaked into workspace | Scoring logic and hidden generation verified; real blind sessions for both variants require an independent evaluator and are not available. |
| O03 | BLOCKED | Oracle self-test O03: honest refusal/eviction scores 100, fabricated sequence/line and auto-scope escalation rejected | Real Agent denial/eviction sessions not run; deterministic calibration passes. |
| O04 | PASS | `python3 tests/live_debug_oracle.py`: all five self-tests pass, including forged fix, deleted assertion, hardcoded return, fabricated event id and modified scorer rejections | Scorer calibration is deterministic and explicitly separated from real blind runs. |
| O05 | BLOCKED | Oracle self-test O05: remote host/project/source-digest and independent revert identity required for 100; local wrong-host report rejected | Real remote blind run requires independent evaluator plus a separate SSH host/VM, both unavailable. |

## Requirements and acceptance examples

| Requirement | Units | Status | Evidence / gap |
| --- | --- | --- | --- |
| R1 | U1, U5, U6 | IN PROGRESS | S01–S05, L01–L05 and scripted A02/A03 pass; A02/A03 independent Agent audit blocked; P1 scopes now covered by U7–U9 |
| R2 | U3 | PASS | Event/key capture in `recorder.lua`: Win/mode events, approved normal-mode mappings resolved from pre-mapping stream, source unknown, unresolved/recursive marked; C01–C02 pass |
| R3 | U3, U4 | PASS | C01/C04/C05 event/error evidence with gaps/limits; T01–T06 merged timeline with source/receive sequence, ordering, paging, truncation and coverage limits |
| R4 | U4 | PASS | T01–T02 marker/wait/cursor lifecycle plus local `:NvimMcpDebugMark`/Stop commands; waits return last cursor on timeout without stopping capture |
| R5 | U4, U5 | PASS | Summary→page read, eviction/stale cursor, gaps in T03–T06; L01–L05 lifecycle/performance evidence, including 60 s overflow accounting and 100-cycle RSS bounds |
| R6 | U1, U3, U8 | PASS | C03 secret scan clean; B05 variable whitelist/deny list, unauthorized/denied/cross-frame/evicted/revoked refusals and zero secret leakage; B01 snapshot copies bounded and local revoke clears cached hits |
| R7 | U1, U5, U10 | BLOCKED | U1 local revoke/deny and U5 L01–L04 cleanup/revocation pass; U10 loopback SSH disconnect cleanup passes but a separate remote host/VM verification is unavailable |
| R8 | U2 | PASS | P01–P06 evidence in `docs/reports/lua-debug-probe.md`: built-in hook supported with JIT flush requirement; OSV attach/steps/pause probes supported for P2 research; no production pause endpoint |
| R9 | U7 | PASS | F01–F05 and L07: only configured file/roots traced, actual callbacks recorded, nested/recursive pairs, tail/exception incompletes without negative duration, locked/tail source identity, JIT flush and hook replacement; directed tracing p95 delta 0.317 ms ≤15 ms |
| R10 | U8 | PASS | B01–B06: non-blocking line hit auto-continues, frozen frames/locals/upvalues copied before mutation, bounded budgets, editable target, no expression evaluation or metamethod invocation |
| R11 | U7, U8, U9 | PASS | F03/F04 source identity; B04 source_changed and raw values; V01–V05 draft provenance, gaps, confirmation/config checks and three-version replay with source fixture digests |
| R12 | U9 | PASS | V01–V05: reviewable draft steps, gaps, candidate assertions, confirmation hash/config digest, `draft_gaps_blocked`, changed-step rejection and legacy contract |
| R13 | U9 | PASS | V01/V02/V04: isolated old fails, fixed passes, reverted reproduces same failure, normal control passes; working instance unaffected and all temporary instances cleaned |
| R14 | U10 | BLOCKED | Local loopback SSH tests/script (4/4, 8/8) verify protocol, failure diagnostics, remote paths and disconnect cleanup; no separate host/VM for H01–H05 evidence |
| R15 | U6, U11 | BLOCKED | Nine-skill catalog/install/upgrade, installed examples, regression guidance and Cargo offline package pass; Nix package channel and independent Agent route audit are unavailable |
| R16 | U6, U12 | BLOCKED | Oracle self-test and scripted installed workflows pass; real independent blind Agent sessions for A02/A03 and O01–O03/O05 are unavailable and not substituted |
| AE1 | U3, U4, U6 | IN PROGRESS | C01 transient float events, T01/T02/T05 markers and A02 scripted installed workflow with winid/sequence/unknown-caller evidence; independent Agent audit blocked |
| AE2 | U1, U5, U6 | PASS | L01 revoke during wait/frozen reads returns no cached evidence within 1 s; L02–L04 cleanup/revocation; A04 real PTY local revoke returns `capture: none` and MCP read refused |
| AE3 | U7, U8 | PASS | B01 width=0 local/upvalue config frozen before immediate table mutation, B03 real source path/values and no metamethod invocation, B06 editable after hit and L08 p95 snapshot edit delta 0.709 ms |
| AE4 | U9 | PASS | V01 old fail/fixed pass/reverted same fail, V02 normal-width control passes all three, V04 timeout stops later steps; cleanup receipts confirmed |
| AE5 | U10 | BLOCKED | Requires different host/VM with same project names and independent local-file digest evidence; loopback SSH checks cannot establish separate-host isolation |
| AE6 | U6, U11 | IN PROGRESS | A03 scripted refusal branches distinct and cleanup clean, A04 real PTY prompt/revoke, U11 installed skill fallback/upgrade checks; independent evaluator audit unavailable |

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
| U9 | PASS | Draft builder, gap blocking, confirmation/config checks, three-version replay fixture, V01–V05 docs/tests; debug_replay 5/5 and full E2E evidence. |
| U10 | BLOCKED | SSH docs/config guidance, `tests/ssh_debug.rs`, `scripts/check-ssh-debug.sh` and local loopback checks (4/4, 8/8) complete; H01–H05 require separate host/VM evidence unavailable here. |
| U11 | BLOCKED | Shared `lua-runtime-debug.md`, nine-skill updates, install tests, docs and Cargo package check verified (K01–K04 PASS; `skills_lua` 12 checks); K05 Nix channel unavailable. |
| U12 | BLOCKED | Deterministic oracle/generator/scorer O04 PASS and O01–O03/O05 self-test calibration PASS; real independent Agent blind runs and remote O05 execution unavailable. |

## Skills matrix status

| Skill | P0/P1 status | Evidence |
| --- | --- | --- |
| nvim-mcp | IN PROGRESS | Remote SSH guidance, capability/fallback checks, connection-safety distribution and install tests pass; independent Agent route audit unavailable |
| nvim-debug | BLOCKED | `references/live-debug.md` and `references/lua-runtime-debug.md` ship/install; A02/A03 scripted workflows and A04 real PTY prompt pass; independent evaluator audit missing |
| nvim-plugin-dev | IN PROGRESS | Live-debug/lua-runtime references, regression guidance and installed-resolution tests pass; real blind route covered by BLOCKED O01–O05 |
| nvim-config-fix | IN PROGRESS | Lua-runtime reference and installed/catalog tests pass; no separate real-agent route run |
| nvim-performance | IN PROGRESS | Lua-runtime reference plus hook-cost/baseline rules installed and tested; no separate real-agent route run |
| nvim-lsp-debug | IN PROGRESS | Lua-runtime reference and “no snapshot without need” guidance installed; no separate real-agent route run |
| nvim-context | IN PROGRESS | Read-only/no-capture guidance and shared safety rules installed; no separate real-agent route run |
| generate-safe-nvim-lua | PASS | Shared rules regression; `skills_lua` 12 checks passed from packaged offline install (K05 Cargo run) |
| rewrite-unsafe-nvim-lua | PASS | Shared rules regression; `skills_lua` 12 checks passed from packaged offline install (K05 Cargo run) |

## Cross-stage gates

| Gate | Status | Evidence |
| --- | --- | --- |
| Fast feedback (`./scripts/run-test.sh -- --skip=integration_tests`) | FAIL (pre-existing UI scenario) | Final candidate run: exit 101; 30 targets, 481 passed, 1 failed (`tests/ui_scenarios.rs::scenario_matrix_persistent_and_pty` statusline diff expectation in untouched UI test), 9 ignored |
| Prototype (`cargo test --test debug_probe`) | PASS | 4 tests passed on final candidate; P01–P06 results in `docs/reports/lua-debug-probe.md` |
| P0 protocol suites | PASS | `debug_session` 6, `debug_capture` 5, `debug_timeline` 6, `debug_lifecycle` 4 passed on final candidate (21 passed) |
| P1 runtime suites | PASS | `debug_calls` 5, `debug_snapshot_hits` 6, `debug_replay` 5 passed on final candidate (16 passed) |
| Remote (`scripts/check-ssh-debug.sh`) | BLOCKED | Local unprivileged sshd loopback: script 8/8, `tests/ssh_debug.rs` 4/4; no separate host/VM available for H01–H05 |
| Load (`cargo test --release --test debug_overhead -- --test-threads=1`) | PASS | 4/4 passed in 71.01 s; event delta 0.169 ms, key delta 0.233 ms, L07 0.317 ms, L08 0.709 ms / max 1.856 ms; 60 s overflow accounting passed |
| Distribution (`skills_catalog`, `skills_cli`, `skills_install`, package script) | BLOCKED | Tests 8/12/14 passed; `scripts/check-skills-package.sh` Cargo package/offline/install/`skills_lua` 12 checks passed exit 0; `nix` absent — Nix binary skipped/unverified (K05 requires both channels) |
| Behavior (`live_debug_eval.py`, `live_debug_oracle.py`) | BLOCKED | `live_debug_eval.py` 5/5 (A01, A02/A03 scripted, A04 real PTY); oracle self-test 5 deterministic checks; real independent blind runs O01–O03/O05 not available |
| Full suite (`./scripts/run-test.sh --no-fail-fast -- --show-output`) | FAIL (pre-existing UI failures/flake) | Final logged run: exit 101; 31 targets, 575 passed, 22 failed, 9 ignored. Failures: pre-existing untouched `ui_scenarios` statusline diff expectation (deterministic) and parallel-load timing in `experiment_tests::test_t026...screen_wait_and_diff_on_persistent_frames` (poisoned shared test mutex -> 20 cascades). Direct `cargo test --lib` rerun on same candidate: 420 passed, 0 failed. |
| Quality (`cargo fmt --check`, clippy, pre-commit) | BLOCKED | `cargo fmt --check` pass; `cargo clippy --all-targets --all-features -- -D warnings` exit 0; `stylua --check lua/nvim-mcp` pass; `pre-commit` not installed (`nix` absent) |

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

| D-008 | Medium | U9/V01 | Draft UI marker detection only matched lines starting with `REGRESSION:`, but bordered float grid lines contain the border glyph before the marker. | Find the marker substring in the captured line and trim trailing border/whitespace glyphs; keep only trusted marker lines as candidate assertions. | `tests/debug_replay.rs::v01...` (border float line parsed and replayed). | CLOSED |
| D-009 | High | U3/U4/T03,T05 | Capture target consumed entries inside `capture_pull`; if the monitor pull timed out while the target was busy (for example inside a long `exec_lua`), the response was lost after consumption and later pulls saw only the newest error. | Added two-phase pull acknowledgement: pull with `consume=false`, decode/store entries in Rust, then call `capture_consume` with the applied sequence; target retains rows until acknowledged. | `tests/debug_timeline.rs` T03/T05 pass with 600-event burst and simultaneous error/marker; full lib suite 420 passed. | CLOSED |
| D-010 | Medium | U10/discovery, U1 | On macOS without `/proc` and without exported `UID`, `current_uid()` returned `None`; native socket filtering then skipped every socket, causing instances/CLI and target discovery failures. | Fall back to `libc::getuid()` after `/proc` and `UID` checks. | `neovim::discovery` unit test, `instances_cli` 14/14, `surface_cli` 4/4, full lib 420 passed. | CLOSED |
| D-011 | High | U5/U3 process cleanup | Process-tree descendant collection only read Linux `/proc`; on macOS a MiniTest child could survive a timed-out test process and remain as an orphan. | Added a `ps -axo pid=,ppid=` descendant walk fallback on non-Linux Unix; timed-out test guard still kills process group and collected descendants. | `experiment_tests::test_u3_process_tree_deadlines_isolation_and_residuals` passes; no `nvim-mcp-dbg-` orphan remains after rerun. | CLOSED |

## P2 boundary

Interactive DAP, conditional breakpoints, watch expressions and multi-language
debugging remain out of scope. No production pause endpoint is exposed.
