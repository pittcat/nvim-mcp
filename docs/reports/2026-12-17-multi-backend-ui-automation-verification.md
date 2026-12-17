# Multi-backend UI automation verification (2026-12-17)

Plan: `docs/plans/2026-12-17-1048-feat-multi-backend-ui-automation-plan.md`

- Code commit: `17d1e65da59c1a6484cc3da47665bb1a469cee6c` on
  `feat/multi-backend-ui-automation` (base `d913049`).
- Worktree: `.worktrees/multi-backend-ui-automation`.
- This report records only checks actually run in this environment. Missing
  desktop, native-capture and blind-Agent evidence stays BLOCKED rather than
  being counted as PASS.

## Environment

| Item | Value |
| --- | --- |
| OS | Linux x64, kernel 7.0.0-43-generic |
| Neovim | `NVIM v0.13.0-dev-ac8459a` |
| Kitty | `kitty 0.51.1` (virtual X11 only) |
| Display | No `DISPLAY`/`WAYLAND_DISPLAY` in the shell; Kitty tests ran under `xvfb-run -a` (virtual X11) |
| Rust | `cargo 1.99.0`, `rustc 1.99.0` |
| Nix / pre-commit / StyLua / markdownlint-cli2 | Not installed |
| ImageMagick `convert` | Not installed |
| Proxy | Shell exports `HTTP_PROXY`/`HTTPS_PROXY` to an internal proxy; loopback HTTP tests were run with proxy variables unset |

## Repository gates

| Command | Result |
| --- | --- |
| `cargo fmt --check` | PASS |
| `cargo clippy --all-targets --all-features -- -D warnings` | PASS |
| `git diff --check` | PASS |
| `cargo test --lib -- --test-threads=1` (proxy variables unset) | 384 passed, 2 failed: `server::core::tests::test_find_targets_for_current_project_filters_stale_sockets` and `..._matches_exact_root_only` fail with `path must be shorter than SUN_LEN` because the worktree path makes the test socket path exceed `SUN_LEN`; pre-existing environment/path limitation, unrelated to this change |
| Default integration binaries (`terminal_pty`, `terminal_png`, `live_ui`, `resource_subscriptions`, `ui_contract`, `ui_protocol`, `ui_regions`, `ui_scenarios`, `ui_stress`, `desktop_capture`, `desktop_terminal`, `instances_cli`, `location_scope`, `server_cli`, `skills_catalog`, `skills_cli`, `skills_install`, `surface_cli`, `--test-threads=1`) | PASS: 93 default tests passed, 8 ignored desktop/Kitty tests not selected; new `a3_static_wait_deadline...`, `a9_missing_kitty...`, `c4_c6_c7_kitty...` tests added after that run were executed separately and passed (below) |
| `python3 tests/skills_lua.py` | PASS: 12 checks |
| `python3 tests/plugin_dev_eval.py` | PASS: 4/4 checks |
| `./scripts/run-test.sh -- --show-output` in `nix develop .` | BLOCKED: Nix is not installed; equivalent cargo build/test commands were run directly |
| `pre-commit run --all-files` | BLOCKED: `pre-commit`, StyLua and markdownlint-cli2 are not installed; cargo fmt, clippy and diff checks were run directly |

## Phase and unit status

| Unit / requirement | Evidence | Status |
| --- | --- | --- |
| U1 / R3 frame history and terminal frames | `neovim::ui::grid`, `history`, `stream` unit tests; `terminal_pty`; `terminal_png`; `ui_stress`; `tests/ui_regions.rs` region/frame tests | PASS |
| U2 / R1, R2 wait and assert | `terminal_pty` A1-A4/source-loss; `ui_regions` A3 timing (`a3_static_wait_deadline_is_not_early_and_success_returns_promptly`, static 1 s wait returned in 950-1500 ms and prompt wait <500 ms on Persistent and PTY); capability declaration test `t089_capability_declarations_match_backend_semantics` | PASS |
| U3 / R10 batch interaction and recovery | `ui_scenarios` matrix and A7/A8/A9; `ui_stress` `a8_*` and `resource_stress_twenty_create_destroy_rounds_restore_baseline`; `a9_missing_kitty_reports_blocked_without_residue`; `desktop_terminal` two-instance ownership under Xvfb | PASS |
| U4 / R4, R5 regions and display columns | `tests/ui_regions.rs` B1-B4 on Persistent and PTY; Kitty scenario matrix exercises regions/text_at/pattern; full Kitty B4 grapheme/emoji/ZWJ/Nerd-font matrix with fixed font version evidence was not separately recorded | PASS (Persistent/PTY + Kitty scenario text) / partial evidence for full Kitty grapheme matrix |
| U5 / R6, R7 matching and failure evidence | `tests/ui_regions.rs` B5-B8; `ui_scenarios` planted counterexamples; `ui_contract` error classes | PASS |
| U6 / R8 structured tool results | `tests/ui_contract.rs` C1-C3 over stdio and HTTP; `ui_protocol` outputSchema assertions | PASS |
| U7 / R9 sandbox resources and subscriptions | `tests/resource_subscriptions.rs`: C4-C8 stdio/HTTP, persistent/PTY, eviction/pagination, TTL non-renewal, session isolation, slow SSE consumer; `c4_c6_c7_pty_screen_resource_read_fixed_frame_and_subscription`; Kitty stdio test under Xvfb; Kitty HTTP test under Xvfb | PASS |
| U8 / R11 Skill delivery | `skills_catalog` (6), `skills_cli` (12), `skills_install` (10); `ui_scenarios` installed-example schema/replay; `python3 tests/skills_lua.py`; `python3 tests/plugin_dev_eval.py` | PASS for automated D1/D2; D3-D7 BLOCKED (see below) |

## Scenario matrix and repeat gates

Six scenarios with planted counterexamples: file search, file tree, completion
menu, float, statusline, async loading.

| Backend | Scenario matrix | 20x float + async | Notes |
| --- | --- | --- | --- |
| Persistent UI | PASS: 6 scenarios + counterexamples | PASS: 20/20 | Default tests |
| PTY | PASS: 6 scenarios + counterexamples | PASS: 20/20 | Default tests |
| Kitty (virtual X11, Xvfb) | PASS: 6 scenarios (`scenario_matrix_kitty_visible_text`) | PASS: 20/20 (`a7_and_async_loading_repeat_twenty_rounds_kitty`) | Virtual X11 only; native screenshot capture BLOCKED because ImageMagick `convert` is absent |
| Kitty native capture | `scenario_matrix_kitty_with_native_capture` failed with `image_unavailable: native capture tool 'convert' is not installed` | — | BLOCKED; no native screenshot evidence collected |
| macOS / Wayland real desktop | Not executed (no real desktop session / self-hosted runner in this environment) | — | BLOCKED |

The virtual X11 Kitty run also passed:

- `cargo test --test desktop_terminal -- --ignored --test-threads=1 --show-output`
  under `xvfb-run -a`: 2/2 passed (`t076_t077_t079_t080_t081_kitty_control_ownership_input_resize_and_close`,
  `a1_a4_a6b_kitty_screen_wait_assert_and_step_references`).
- `cargo test --test resource_subscriptions c4_c6_c7_kitty_screen_resource_read_and_subscription -- --ignored --test-threads=1 --show-output`
  under `xvfb-run -a`: passed.
- `cargo test --test resource_subscriptions c4_c6_c7_kitty_http_screen_resource_read_and_subscription -- --ignored --test-threads=1 --show-output`
  under `xvfb-run -a`: passed.
- `cargo test --test ui_scenarios scenario_matrix_kitty_visible_text -- --ignored --test-threads=1 --show-output`
  under `xvfb-run -a`: passed.

## Adversarial findings and fixes

1. **PTY function-key escape sequences were wrong.** `keys_to_bytes` mapped F7/F8/F9 to
   `21~`/`23~`/`20~`; the PTY file-tree scenario caught F7 not collapsing the tree.
   Fixed to standard xterm sequences `18~`/`19~`/`20~`; the PTY matrix then passed.
2. **Structured invalid-plan error contract.** Existing experiment tests expected
   no `error_type` for invalid plans while the structured-error contract emits
   `invalid_params`. Updated those assertions; both experiment suites pass.
3. **Skill identifier validation allowlist.** The skill content test scans
   backticked identifiers; new UI automation terms and `references/ui-automation.md`
   were missing from the allowlist and failed `skills_only_name_existing_tools_and_parameters`.
   Added the documented identifiers.
4. **Skill catalog completeness.** `nvim-plugin-dev` reference files
   `references/exploration.md` and `references/ui-testing.md` existed in the source
   tree but were not in `src/skills/catalog.rs`, causing full-install byte-identity
   checks to fail. Added them to the catalog.
5. **Shared reference wording.** Aligned the shared doc with the catalog test
   requirement that fixed frames are “not subscribable”.
6. **Clippy gate cleanup.** Fixed warnings introduced/triggered in changed code:
   too-many-arguments on replay helpers, complex types (frame matcher, frame sink,
   cursor block, notify future), wrong self convention on region `to_json`,
   collapsible `if`s, redundant closures, unused `wayland_requires_portal`
   re-export, and result-large-err allowances on existing sandbox/health helpers.
7. **Test hygiene.** The scenario repeat test cleans up the float left open by
   the intentional counterexample; PTY resource static-subscription test waits
   for trailing terminal redraw before asserting no spurious notification.

## Blocked / unverified items (not counted as PASS)

- **Real macOS and Linux Wayland desktop runs** (`.github/workflows/CI.yaml`
  `desktop-macos` / `desktop-linux-wayland`): not executed here. Linux X11
  Xvfb runs are supplementary and do not replace real desktop evidence.
- **Native Kitty screenshot capture**: blocked by missing ImageMagick `convert`;
  `desktop_capture` ignored tests were not run. Kitty visible-text scenarios and
  resource tests passed under Xvfb.
- **Independent blind Agent D3-D7**: not executed. Only automated D1/D2 skill
  install/catalog checks and scripted scenario replay were run. Per the plan,
  scripted checks cannot replace independent blind-Agent records; D3-D7 remain
  unverified.
- **Full Kitty grapheme/font matrix (B4) with recorded font versions**: not
  separately recorded; Persistent and PTY B1-B8 tests passed and Kitty scenario
  text/regions/patterns passed, but the full font-version/emoji/ZWJ/Nerd-font
  cross-backend evidence is incomplete.
- **Nix/pre-commit gate**: Nix, `pre-commit`, StyLua and markdownlint-cli2 are
  unavailable in this environment. `cargo fmt --check`,
  `cargo clippy --all-targets --all-features -- -D warnings`, `git diff --check`,
  and the Python skill checks passed directly.
- **Two lib tests** fail only because the worktree path length exceeds Unix
  socket `SUN_LEN` in this environment; they are pre-existing path-dependent
  tests, not failures in the changed behavior.
