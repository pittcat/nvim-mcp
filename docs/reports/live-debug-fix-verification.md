# Neovim Live Debug Authorization and Replay Fix — Verification

- Plan: [2026-12-19-0716-fix-live-debug-authorization-replay-plan.md](../plans/2026-12-19-0716-fix-live-debug-authorization-replay-plan.md)
- Baseline commit: `8e77721ce9c9371c44385b8bf97cb4b3f5787d68`
- Candidate: working tree based on `8e77721` (uncommitted fix set; `git diff --stat` at verification time)
- Host: macOS 24.6.0 arm64
- Toolchain: rustc/cargo 1.100.1, Neovim 0.13.0, LuaJIT 2.1.1795877850
- Isolated test inputs: temporary HOME/XDG/socket/project per test; synthetic canaries only. The pre-existing review probes are preserved under `target/review-8e77721/` (build-local, not part of the repository).

## Unit results

| Unit | Change | Verification | Result |
| --- | --- | --- | --- |
| U1 Minimize error evidence | Target fingerprints message lines instead of retaining raw lines; error entries keep code/class/location/count with `message_redacted`; Rust re-sanitizes error entries and rejects non-whitelisted fields; collector gap details are generic | `cargo test --test debug_capture` (C03/C04/C05 + new C06), repair probe `errors` | PASS |
| U2 Bind breakpoints to approved sources | Canonical real-path authorization for calls/variables; unresolvable paths and escaping symlinks rejected; aliases precomputed and sent by server; modified/reloaded source marks hit `source_changed`/`valid:false`, removes breakpoint, rejects stack even without `list`; existing line identities stay untouched | `cargo test --test debug_calls --test debug_snapshot_hits` (F01–F05, B01–B08 including new B07), probe `link`, `changed` | PASS |
| U3 Filter every frame and nested value | Per-frame source authorization in target; unauthorized/dynamic frames keep only safe location + `restricted_reason`; nested normalized denied keys removed before references; Rust re-filters frames, scopes, names and nested values; no metamethod calls | `cargo test --test debug_snapshot_hits` (B01–B08 including new B08), probe `vars` | PASS |
| U4 Verify consent and collector receipts | Protocol 3/filtered capability required before reservation; collector start distinguishes missing module, thrown error, nil result and invalid/missing receipt; partial installation rolls back listeners; activation receipt and target queue verified; absent queue becomes coverage gap | `cargo test --test debug_session` (S01–S06 including new S06), live_debug_eval A02/A03/A04 | PASS |
| U5 Close and purge both sides | Frozen transitions keep monitor alive to read deadline; expiry clears events, gaps, loss anchors, UI frame copies, stack hits and drafts without requests; local stop with lost MCP client starts independent target retention timer and destroys the temporary queue by the read deadline | `cargo test --lib debug::recording::tests`, `cargo test --test debug_lifecycle` (L01–L05), long probe `lost` | PASS |
| U6 Recheck draft authorization | Draft validation refreshes session authorization; final admission check runs after all asynchronous preparation, ordered against close/clear; expired, revoked, cleared, invalidated and missing sessions reject before any step; legacy requests unchanged | `cargo test --test debug_replay` (V01–V06), long probe `expiry` | PASS |
| U7 Preserve range and loss evidence | Target overflows become `target_queue_overflow` gaps with receive anchor and source range; Rust eviction remains separate; bounded UI frame copies tied to receive sequence/event ids; only frames captured for the requested range are used, retained after stop until read deadline; hash covers steps, evidence ids and gaps | `cargo test --test debug_replay` (V01–V07), `cargo test --test debug_timeline`, probes `ui`/`overflow` | PASS |
| U8 Verify installed workflows and publish evidence | Updated docs and all affected shared/Skill references; expanded installed artifact checks | `cargo test --test skills_catalog --test skills_cli --test skills_install`, `scripts/check-skills-package.sh`, `python3 tests/live_debug_eval.py` | see checks below |

## Original scenario mapping (changed assertions)

| Scenario | Re-verified with | Result |
| --- | --- | --- |
| C03 | `debug_capture` C03/C06: typed/input secret and failed-search/illegal-command/async-error secrets absent from target queue, responses, draft and server log | PASS |
| C04/C05/T05 | `debug_capture` C04/C05, `debug_timeline` T05: repeated error codes counted, pre-start error excluded, reset gap explicit, post-clear error wakes, raw text absent | PASS |
| S05/A04 | `debug_session` S05/S06, PTY A04 in `live_debug_eval.py`: rollback keeps existing UI grant, consent/revoke/status display | PASS |
| B04/B05 | `debug_snapshot_hits` B04/B05/B07/B08: reload without list reports `source_changed`, stack rejects discarded hit, other breakpoint works, unauthorized refs/frames/nested keys return no data | PASS |
| T03/T06 | `debug_timeline` T03/T06, `debug_replay` V07: target vs Rust loss distinct, target overflow gap blocks draft, frozen copy readable until expiry | PASS |
| V03/V04 | `debug_replay` V03/V04/V06/V07: gaps block execution, expired/cleared drafts reject with zero steps, sandbox destroyed | PASS |
| A01/K02 | `live_debug_eval.py` A01, `skills_install` conflict/force/preview/clean install tests | PASS |
| A02/A03 | `live_debug_eval.py` installed transient-float and refusal paths (5/5 checks) | PASS |
| O01–O05 | `python3 tests/live_debug_oracle.py` deterministic self-test | PASS (script self-test only) |

## Defect closure

| Review ID | Defect | Fix location | Regression evidence | Status |
| --- | --- | --- | --- | --- |
| P0-01 | Failed search term exposed in error message | `lua/nvim-mcp/recorder.lua` message fingerprinting + code-only summaries; `src/server/debug/recording.rs::sanitize_error_entry` | `debug_capture` C04/C06; probe `errors` | CLOSED |
| P0-02/03 | Nested token and caller locals returned with single-file variables scope | `lua/nvim-mcp/runtime.lua` frame scope + nested key filtering; `src/server/debug/stack.rs::sanitize_hit/sanitize_value` | `debug_snapshot_hits` B08; probe `vars` | CLOSED |
| P0-04 | Symlink under approved root hits/authorizes external file | `src/server/debug/breakpoint.rs::file_authorized`; `source.rs`; `runtime.lua` alias-only binding | `debug_snapshot_hits` B07; probe `link` | CLOSED |
| P0-08 | Injected recorder start throw reported as recording | `lua/nvim-mcp/ui.lua::capture_activate` receipt validation; `recording.rs` activation receipt/queue verification | `debug_session` S06; probe `fail` | CLOSED |
| P0-07 | Killed MCP + local stop retains target queue past read deadline | `lua/nvim-mcp/ui.lua::capture_local_stop` retention timer; `debug_lifecycle` L05; probe `lost` | L05 reference count reaches zero by ~60 s | CLOSED |
| P0-06 | Expired draft still verified and executed | `lib`, `tools.rs` validation + final admission; `recording.rs` monitor expiry | `debug_replay` V06; probe `expiry` | CLOSED |
| P0-09 | 800 markers: target dropped 288 with no gap and executable UI draft | `recording.rs` target loss anchors; `replay.rs` gap gating; `recording.rs::draft_session` | `debug_replay` V07; probe `overflow` | CLOSED |
| P1-01 | Candidate assertion changed from first to second and vanished after stop | `recording.rs` bounded UI frame snapshots + range selection; `replay.rs` frame-scoped assertions/hash | `debug_replay` V07; probe `ui` | CLOSED |
| P1-02 | Reloaded modified source returned new values for old breakpoint without list | `recording.rs` hit/freeze/source check + invalidated hit set; `breakpoint.rs` stored fingerprint | `debug_snapshot_hits` B07; probe `changed` | CLOSED |
| P0-05 | Frozen early-exit path retained Rust caches without requests | `recording.rs` monitor returns to Frozen loop; `expire_read_window` + `clear_retained_caches` | `cargo test --lib debug::recording::tests` controlled-clock test; V06/L05 real-time windows | CLOSED |

## Commands and outputs

| Check | Command | Result |
| --- | --- | --- |
| Rust unit | `cargo test --lib debug::recording::tests` | 1 passed |
| Capture protocol | `cargo test --test debug_capture` | 6 passed |
| Session protocol | `cargo test --test debug_session` | 7 passed |
| Timeline | `cargo test --test debug_timeline` | 6 passed |
| Lifecycle | `cargo test --test debug_lifecycle` | 5 passed (L05 real-time retention elapsed 60124 ms) |
| Runtime | `cargo test --test debug_probe` | 3 passed; P05 passed on isolated rerun (first parallel run hit a pre-existing swap-file E303 in a parallel OSV probe; not reproduced alone) |
| Calls | `cargo test --test debug_calls` | 5 passed |
| Snapshot/hits | `cargo test --test debug_snapshot_hits` | 8 passed |
| Replay | `cargo test --test debug_replay` | 7 passed (including 64 s real-time V06) |
| Performance | `cargo test --release --test debug_overhead -- --test-threads=1 --show-output` | 4 passed; event p95 delta median 0.166 ms (≤5), directed call p95 delta median 0.334 ms (≤15), snapshot edit p95 delta median 0.870 ms with max hit 1.586 ms (≤30/≤100), 60 s overflow accounting PASS |
| Installed skills | `cargo test --test skills_catalog --test skills_cli --test skills_install` | 8 + 12 + 14 passed |
| Skills package/offline | `scripts/check-skills-package.sh` | cargo offline list/install OK; Nix absent (unverified) |
| UI/resource/sandbox regression | `cargo test --test live_ui --test resource_subscriptions --test sandbox_lifecycle` | 2 passed; 6 passed / 2 ignored (Kitty desktop); 4 passed |
| Deterministic behavior eval | `python3 tests/live_debug_eval.py` | 5/5 passed (A01–A04 + artifacts) |
| Deterministic oracle | `python3 tests/live_debug_oracle.py` | 5/5 self-tests passed; real blind O01–O05 runs require an independent evaluator |
| Repair probe (quick) | `PYTHONPATH=tests python3 target/review-8e77721/probe.py errors vars link changed fail ui overflow` | errors redacted; vars caller/nested filtered; link rejected; changed `source_changed`; fail `collector_install_failed`; ui pinned to first; overflow gap blocks |
| Long probe | `PYTHONPATH=tests python3 target/review-8e77721/probe.py expiry lost` | expiry draft rejected with `authorization_expired`; after lost MCP + local stop, `capture_pull` at 65 s returned `{}` |
| Format/quality | `cargo fmt --check`, `stylua --check lua/`, Clippy, pre-commit | fmt OK, stylua OK, clippy `-D warnings` OK; `pre-commit`/`nix` not installed (BLOCKED for those two lanes) |
| Real old-binary upgrade | Built `03a436a` binary in `/tmp`; installed with old binary, then candidate `--dry-run`, conflict, `--force --dry-run`, `--force` in a directory with spaces/Chinese | old install 9 skills with no live-debug; conflict exit 1 and preserved old file; dry-run wrote nothing; force updated SKILL, installed live-debug/lua-runtime, preserved user file; fresh install 9 skills; single `nvim-debug` install 1 skill |
| Overflow accounting (final) | `cargo test --test debug_overhead l05_overflow_accounting_for_sixty_seconds -- --show-output` | PASS after bounding loss gaps to keep summary <= 4 KiB (target source_total accounting, target drops, Rust evictions, RSS all within gates) |
| Full suite (final candidate) | `./scripts/run-test.sh --no-fail-fast -- --show-output` | See full-run summary below: all fix-related and new tests pass; only pre-existing `--lib` read-document path failure and `ui_scenarios` statusline failure remain; 9 kitty/desktop-only tests ignored with reasons |
| Baseline comparison | `03a436a` `cargo test --lib test_read_document_checked_refuses_changed_context` | Fails identically at `src/neovim/integration_tests.rs:1904` (`document path changed` with `/private/var/...`), confirming pre-existing environment failure |

## Full-run summary (final candidate)

`./scripts/run-test.sh --no-fail-fast -- --show-output`:

- Library/unit suite: **420 passed, 1 failed** — only `neovim::integration_tests::test_read_document_checked_refuses_changed_context`; reproduced identically on baseline `03a436a`.
- Integration targets: `debug_capture` 6, `debug_session` 7, `debug_timeline` 6, `debug_lifecycle` 5, `debug_probe` 4, `debug_calls` 5, `debug_snapshot_hits` 8, `debug_replay` 7, `debug_overhead` 4, `live_ui` 2, `skills_catalog` 8, `skills_cli` 12, `skills_install` 14, `sandbox_lifecycle` 4, `resource_subscriptions` 6 (+2 ignored), `ui_stress` 6, `server_cli` etc. all passed.
- `ui_scenarios`: **3 passed, 1 failed, 3 ignored** — only the documented pre-existing statusline assertion (`tests/common/ui_scenarios.rs:488`).
- Ignored (9): Kitty desktop-only screen/resource scenarios and one native window-capture desktop permission test; not counted as passes.
- Final candidate exit status: `101` solely from the two pre-existing failures above; no new test failure remains.

## Remaining limitations / blocked items

- Full-suite known failures (not caused by this fix set, rechecked independently): `tests/common/ui_scenarios.rs::scenario_matrix_persistent_and_pty` fails at the statusline assertion (`statusline diff missing branch change` at `tests/common/ui_scenarios.rs:488`), matching the pre-existing failure recorded in the fix plan for `03a436a` and `e9936f4`; `neovim::integration_tests::test_read_document_checked_refuses_changed_context` fails in this macOS `/var` → `/private/var` temp-path environment (`context_changed: document path changed`), touching no changed file; `tests/debug_probe.rs::p05` passed in isolation but once failed under full parallel load with `E303: Unable to open swap file` (scratch swap collision during parallel OSV probes), not reproduced alone.
- Independent Agent blind evaluation (original O01–O03/O05 with real fresh-context agents) is **BLOCKED** in this environment: no independent evaluator/evaluation harness was supplied. Deterministic oracle self-tests pass, but they do not substitute for an independent blind run.
- Real independent SSH host verification (original H01–H05 / separate filesystem) is **BLOCKED** here: no second authorized host/VM is available; local SSH docs/checks and protocol tests are updated but not claimed as separate-host proof.
- Nix packaging (`K05` Nix channel) is not re-run here unless `nix` is available in the environment; Cargo/embedded skill installation checks pass.
- P2 interactive DAP pause, condition breakpoints, watch expressions and working-instance pause remain deferred.
