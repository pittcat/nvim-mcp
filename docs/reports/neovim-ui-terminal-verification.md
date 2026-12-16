# Neovim UI automation and terminal verification evidence

Date: 2026-12-17 (plan date 2026-12-16)
Plan: `docs/plans/2026-12-16-2021-feat-neovim-ui-terminal-plan.md`
Result labels: **passed** (automated command in this repository), **failed**
(kept with the original failure), **environment-blocked** (missing desktop,
real plugin/Agent fixture or controlled runner; must be re-run there),
**not-run** (explicitly outside what this run executed).

## Environment

| Field | Value |
| --- | --- |
| Source | commit `0c94c80` plus the U12 documentation/test/CI changes in this branch |
| OS | macOS Darwin 24.6.0 (arm64), local desktop session exercised for Kitty and screencapture |
| Neovim | `NVIM v0.13.0`, LuaJIT, build type Release |
| Rust | cargo 1.100.1, clippy 1.100.1, local rustfmt |
| Kitty | `/opt/homebrew/bin/kitty` 0.46.1 installed; real GUI window, input, observe, absolute cell resize, native capture and cleanup **passed** locally (see below) |
| ... | No Linux X11, Wayland portal or headless-desktop runner was available in this session |
| Network/dependency lock | `Cargo.lock` updated with `portable-pty 0.9`, `vt100 0.15`, `png 0.17`, `fontdb 0.23`, `ab_glyph 0.2`, `unicode-width 0.2` |

## Automated evidence

Commands were run from the repository root. Integration tests that need
Neovim rebuild `nvim-mcp` first through `./scripts/run-test.sh`.

| Scope | Command | Result |
| --- | --- | --- |
| U1 grid model T001–T009 | `cargo test --lib neovim::ui::grid` | **passed**: 9 passed |
| U4/U6 history model T025–T034 | `cargo test --lib neovim::ui::history` | **passed**: 10 passed |
| U2 stream model T010–T014, T017 | `cargo test --lib neovim::ui::stream` | **passed**: 6 passed |
| U8/U9/U10/U11 terminal model and offline checks | `cargo test --lib server::debug::terminal` | **passed**: 13 passed (PTY/DSR/resize/OSC/keys/write report, renderer T068–T071, Kitty identity/key checks, capture T083/T084/T088) |
| U9 artifact budget/isolation T072–T075 | `cargo test --lib server::debug::artifacts` | **passed**: 6 passed |
| U7 health summary model T051–T056 | `cargo test --lib server::debug::health` | **passed**: 7 passed |
| Real RPC/AE1/persistent UI | `./scripts/run-test.sh -- --show-output test_complete_extmarks_statusline_and_screen_probes` | **passed**: 1 passed |
| Persistent attach, UIEnter once, 100x30 resize (T020/T021/T097) | `./scripts/run-test.sh -- --show-output test_t020_t021_t097_persistent_ui_attaches_once_and_resizes_on_complete_frame` | **passed**: 1 passed |
| AE1 Chinese text, float geometry/width/visibility and failure stopping (T001/T044/T046/T049) | `./scripts/run-test.sh -- --show-output test_t001_t044_t046_ae1_chinese_float_geometry_and_visibility` | **passed**: 1 passed |
| Wait/diff/next-refresh/baseline errors (T026–T030/T033) | `./scripts/run-test.sh -- --show-output test_t026_t027_t028_t030_t033_t097_screen_wait_and_diff_on_persistent_frames` | **passed**: 1 passed |
| Live authorization lifecycle (T035/T037/T038/T040/T041/T042) | `./scripts/run-test.sh -- --show-output test_t035_t037_t038_t040_t042_live_ui_authorization_lifecycle` | **passed**: 1 passed |
| Health request branches and summary (T051/T052/T099) | `./scripts/run-test.sh -- --show-output test_t099_t051_t052_health_request_branches_and_summary` | **passed**: 1 passed |
| PTY real TUI, Chinese input, resize, recover, PNG capture/session isolation (T058/T061/T062/T064/T068/T073/T074/T075) | `./scripts/run-test.sh -- --show-output test_t058_t061_t062_t064_t068_t073_t074_t075_pty_terminal_and_png_evidence` | **passed**: 1 passed |
| Stdio schema/tool discoverability and legacy compatibility (T089/T096/T099) | `cargo test --test ui_protocol -- --show-output` | **passed**: 3 passed |
| Session isolation and short PTY create/observe/capture/destroy cycles (T090/T095) | `cargo test --test ui_stress -- --show-output` | **passed**: 2 passed |
| Real Kitty local smoke (T078/T079/T080/T082 partial) | manual stdio MCP run against `/opt/homebrew/bin/kitty 0.46.1` on this macOS desktop | **passed**: dedicated Kitty create (40x12), `input` typed `中文ABC` and `observe_terminal` returned `中文ABC` via `get-text`, absolute cell resize 50x12→60x20→50x12 returned actual window size, `capture` produced native macOS single-window PNG (`native_macos_window`, 22,820 bytes, 681 colors, `simulated:false`), destroy reaped kitty and removed the private directory. Adjacent same-title window isolation, minimized/occluded handling and permission revoke/regrant remain **not-run**. |
| Dedicated test files | `cargo test --test live_ui --test terminal_pty --test terminal_png --test desktop_terminal --test desktop_capture` | **passed**: 8 passed (missing plugin refusal, target-scoped grant, PTY input/resize/recover, PNG/session scope, missing Kitty cleanup, PTY availability without desktop adapter) |
| Real macOS desktop tests (ignored by default) | `cargo test --test desktop_terminal --test desktop_capture -- --ignored --test-threads=1 --show-output` | **passed** on this macOS desktop: two dedicated same-title Kitty instances kept input isolated, 50x12→60x20 resize read back actual 60x20, explicit ctrl-c recovery, close reaped owned Kitty process while other instance stayed usable; native `screencapture -l` capture produced `native_macos_window` PNG with `simulated:false`, MCP image content only in owning session and image invalid after destroy (T076/T077 partial/T079/T080/T081/T082 partial/T086/T087 partial/T074) |
| Float occlusion/geometry | `./scripts/run-test.sh -- --show-output test_t045_t046_overlapping_floats_use_window_identity_zorder_and_actual_screen_rect` | **passed**: window-id selection, z-order masking, full-occlusion visibility and screen rect |
| Static quality | `cargo clippy --all-targets --all-features -- -D warnings` | **passed**: 0 warnings/errors |
| Formatting | `cargo fmt --all -- --check` | **passed** in this local toolchain after formatting changed files |
| Full repository regression | `NO_PROXY=127.0.0.1,localhost ./scripts/run-test.sh --no-fail-fast -- --show-output` | **failed** initially: lib 344 passed / 4 failed; after fixing the docs parameter mismatch, `cargo test --lib` reported 355 passed / 3 failed before the later restored history and float-occlusion tests were added; current lib test inventory is 359 tests with those 3 environment failures preserved (the three macOS temp-path/discovery environment failures below); `instances_cli` 10/4; `surface_cli` 0/4; all new UI/terminal/protocol suites passed. Three lib failures are environment path issues (`/var` vs `/private/var` canonicalization and native runtime socket discovery under the macOS temp directory); one docs parameter mismatch was fixed and its test re-run **passed**. The `instances_cli`/`surface_cli` failures show the same macOS temp-path canonicalization (`no_instance` instead of `completed`/`ambiguous_instance`) and were not caused by this plan's files. |

## Plan requirement and scenario coverage

| Plan items | Evidence status |
| --- | --- |
| R1, T001–T009 | **passed**: grid model suite, AE1 integration |
| R2, T010–T017 | **passed** for model/stream ordering, split frames, early/delayed first frame, cancellation, invalidation/re-sync; fault-injected redraw/detach errors (T015) and queue-overload protocol test (T017 full) are covered by code paths but have no dedicated live fault test in this run |
| R3, R4, T025–T034 | **passed**: history model and persistent wait/diff integration; float z-order/occlusion helper implemented and geometry part covered by AE1 |
| R5 | **passed** for old `screen`/`debug_sandbox`/`debug_check_health` tests and schema compatibility (`ui_protocol` T096); full old plugin/Agent flow E8 is **not-run** |
| R6, R7, T035–T043, T098 | **passed** for target-specific observe/input grants, forged-field rejection, detach/revoke, reconnect invalidation, wait revocation, original-process preservation; real manual prompt interaction, cross-HTTP-session challenge replay, expired TTL and stalled-observe race (T036/T039/T041 expiry/T098) are partly covered or **environment-blocked** for a real desktop user prompt |
| R8, T044–T050 | **passed** for AE1 content/width/height/relative/anchor/row/count and failure stopping; z-order occlusion, multi-window/tab, moving-float retry and complete-menu cross-check are implemented (`floats` probe + `query` composition) with model/basic integration coverage, dedicated multi-float fixture tests **not-run** |
| R9, T051–T057, T099 | **passed** for summary model, validation branches, missing/deferred lazy status, real `vim.lsp` + missing component aggregation; real timeout + error child pair, startup duplicate messages through a real lazy fixture (T054) and side-effect counter equality (T057) are **not-run** or model-only |
| R10, R12, R13, T058–T067, T100 | **passed** for real PTY TUI Chinese input/read/resize/recover, DSR/OSC model, glyph rendering and PNG validation/budgets; short-write/EIO injection (T065), prompt-RPC-block independent recover (T064 real prompt), repeated crash close (T066) and lock-held concurrent observe (T100) have implementation paths/tests at model level but were not all exercised with live fault injection |
| R11, T076–T088 | **passed locally on macOS** for real Kitty window ownership/input/observe/resize/recover/close and native single-window capture/session cleanup; **not-run / environment-blocked** for Linux X11, Wayland portal user selection, adjacent same-title OS window pixel discrimination (T082 full), occlusion/minimize capture cases (T085), drag scaling (T086 full) and Screen Recording permission revoke/regrant (T084); those require the controlled Linux/X11, Wayland and permission-cycle desktop runners |
| R14, T089–T096 | **passed** for stdio schema/validation, PTY cycles, session isolation and clippy/fmt; HTTP two-client cross-session frame/image isolation (T090 full HTTP), high-refresh mixed RPC/subscription test (T095 full), package/nix build and `pre-commit run --all-files` are **not-run** in this session |
| E1–E8 real plugin/Agent | **not-run / environment-blocked**: no fixed Telescope/nvim-cmp/lazy.nvim real plugin copies, no real Agent session and no real user approval/desktop runner were available. Existing diagnostics/plugin-fix/replay tests and this run's isolated experiments are not substitutes. |
| S1–S8 stress gates | **not-run** except short PTY lifecycle cycles (3 rounds) and unit/model properties; no 30-minute RSS, 1,000-sample p95, 100-round lock-reversal or 100-seed stress run was performed. No conclusions about S1–S8 thresholds are claimed. |

## Failures kept for follow-up

1. Full-suite lib run: 3 environment-related failures remained:
   - `neovim::discovery::tests::plugin_and_native_enumeration_only_accepts_unix_sockets`
   - `neovim::integration_tests::test_discovery_finds_native_runtime_socket_without_plugin`
   - `neovim::integration_tests::test_read_document_checked_refuses_changed_context`
2. `tests/instances_cli.rs::discovery::*` (4) and `tests/surface_cli.rs` (4) failed
   with `no_instance` on macOS temp paths (`/var` vs `/private/var`).
3. The docs/schema test `debug_docs_parameters_and_limits_match_schema` failed
   on the first run because the docs listed a serde alias (`terminal_input`)
   instead of the schema action name (`input`); the documentation was corrected
   and the test re-run passed.

## Cleanup and artifacts

- Test experiments and PTY cycles destroyed their owned processes and private
  directories; `tests/ui_stress.rs` checks private directory counts after each
  cycle.
- No PNG artifacts, absolute private paths or sentinel screen text are stored in
  default logs or metadata assertions; tests explicitly verify metadata and
  error redaction (`T075`, `T084`).
- Flake/dev shell gained `xvfb`, ImageMagick and CJK/DejaVu fonts for future
  virtual-X11 and deterministic rendering checks; no new packaged skills were
  added, preserving the existing nine-skill install contract.

## Reviewer checklist before complete acceptance

- Run CI macOS and Linux PTY jobs and the self-hosted `desktop-macos`,
  `desktop-linux-x11`, `desktop-linux-wayland` jobs; attach raw PNG evidence and
  permission/portal outcomes.
- Run E1–E8 with pinned plugin versions, checksums and genuine user approval;
  keep failed Agent trajectories separately numbered.
- Run S1–S8 on the fixed machine and record baselines, p95/RSS/FD data and
  cleanup reports.
- Re-run the full repository regression with the repository-pinned Nix
  toolchain and reconcile the macOS temp-path failures above.
