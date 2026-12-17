# Multi-backend UI automation verification (2026-12-17)

Plan: `docs/plans/2026-12-17-1048-feat-multi-backend-ui-automation-plan.md`

- Code commits: `17d1e65da59c1a6484cc3da47665bb1a469cee6c` and
  `bd10556ec7191ecf6eed1d9f7c8893512f61ae4d` on
  `feat/multi-backend-ui-automation` (base `d913049`). The second commit adds
  adversarial fixes (grapheme-aware PTY cells, Kitty cursor parsing, bounded
  region evidence and byte-safe page truncation) and their regression tests.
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
| Kitty / PTY font fixture | Kitty config `font_family monospace`, `font_size 12.0`; host `fc-match monospace` -> `DejaVu Sans Mono Book` (`/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf`), with Noto Sans Mono CJK fallback present |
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
| `cargo test --lib -- --test-threads=1` (proxy variables unset) | 386 passed, 2 failed: `server::core::tests::test_find_targets_for_current_project_filters_stale_sockets` and `..._matches_exact_root_only` fail with `path must be shorter than SUN_LEN` because the worktree path makes the test socket path exceed `SUN_LEN`; pre-existing environment/path limitation, unrelated to this change |
| Default integration binaries (`terminal_pty`, `terminal_png`, `live_ui`, `resource_subscriptions`, `ui_contract`, `ui_protocol`, `ui_regions`, `ui_scenarios`, `ui_stress`, `desktop_capture`, `desktop_terminal`, `instances_cli`, `location_scope`, `server_cli`, `skills_catalog`, `skills_cli`, `skills_install`, `surface_cli`, `--test-threads=1`) | PASS: 95 default tests passed, 9 ignored desktop/Kitty tests not selected; full command log checked per binary (`terminal_pty` 4, `terminal_png` 1, `live_ui` 2, `resource_subscriptions` 6/2 ignored, `ui_contract` 2, `ui_protocol` 4, `ui_regions` 6/1 ignored, `ui_scenarios` 4/3 ignored, `ui_stress` 6, `desktop_capture` 2/1 ignored, `desktop_terminal` 1/2 ignored, `instances_cli` 14, `location_scope` 5, `server_cli` 6, `skills_catalog` 6, `skills_cli` 12, `skills_install` 10, `surface_cli` 4) |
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
| U4 / R4, R5 regions and display columns | `tests/ui_regions.rs` B1-B4 on Persistent and PTY; `b4_grapheme_matrix_and_cursor_columns_persistent_and_pty` covers `é`, emoji, family ZWJ, Nerd PUA `U+E0B0`/`U+F000`, spaces, preset column 11 and cursor; `b4_grapheme_matrix_and_cursor_columns_kitty` passed under Xvfb with `columns_source=text_grapheme_width` and cursor col 11; wrong-column and wide-boundary assertions fail as required | PASS (all three backends; Kitty virtual X11, configured monospace font above) |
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
- `cargo test --test ui_regions b4_grapheme_matrix_and_cursor_columns_kitty -- --ignored --test-threads=1 --show-output`
  under `xvfb-run -a`: passed.
- `cargo test --test ui_scenarios a7_and_async_loading_repeat_twenty_rounds_kitty -- --ignored --test-threads=1 --show-output`
  under `xvfb-run -a`: passed 20/20 rounds.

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
8. **PTY ZWJ/emoji/Nerd grapheme clusters corrupted the VT screen.** Real Neovim
   emits a ZWJ emoji cluster as one grapheme of width 2, while upstream `vt100`
   0.15.2 placed each codepoint with per-char widths and stored at most six
   codepoints per cell. Neovim's later cursor moves then overwrote cluster cells;
   `b4_grapheme_matrix_and_cursor_columns_persistent_and_pty` failed on PTY with
   truncated text. Added a local MIT-licensed `vendor/vt100` patch (`String`
   cells, grapheme-continuation append and `UnicodeWidthStr` width updates),
   wired it via `Cargo.toml` (package `include` updated) and documented it in
   `vendor/vt100/README.md`. Persistent and PTY B4 matrix now pass; existing
   PTY/PNG/scenario tests still pass.
9. **Kitty get-text cursor block trailing newline lost cursor availability.**
   Real `kitty @ get-text --add-cursor` output ends with `\x1b[2 q\n`; the parser
   rejected the tail because of the newline, so Kitty frames reported
   `cursor_available=false` and cursor assertions returned `unsupported_capability`.
   `parse_cursor_block` now trims trailing line terminators and a unit regression
   was added; the real Kitty B4 matrix now passes the cursor col 11 assertion.
10. **Region-scoped wait timeout leaked outside text after a resize.** When the
    last frame no longer fit the requested region, `screen_wait`/terminal wait
    evidence fell back to a whole-frame excerpt and `last_frame.summary_json()`.
    Added `region_scoped_excerpt`/`region_scoped_summary` and applied them in
    `screen_wait_step` and `augment_wait_evidence`; added concurrent PTY resize
    regression `b8_region_wait_timeout_after_resize_never_leaks_outside_text`
    (passes; excerpt is null and `last_frame.lines` is empty on invalid region).
11. **Long multibyte line page truncation used character count as bytes.**
    `Frame::page_json` could exceed the 256 KiB/byte budget for CJK/emoji lines.
    Switched to `truncate_utf8`; added `page_json_long_multibyte_line_respects_byte_budget`
    unit test.
12. **`Frame::content_eq` ignored cursor availability and column source.**
    A newly untrusted Kitty/PTY frame could compare equal to an older trusted
    frame and reuse stale cursor evidence. `content_eq` now compares
    `cursor_available` and `columns_source`; added unit test.

## Blocked / unverified items (not counted as PASS)

- **Real macOS and Linux Wayland desktop runs** (`.github/workflows/CI.yaml`
  `desktop-macos` / `desktop-linux-wayland`): not executed here. Linux X11
  Xvfb runs are supplementary and do not replace real desktop evidence.
- **Independent blind Agent D3-D7**: not executed. Only automated D1/D2 skill
  install/catalog checks and scripted scenario replay were run. Per the plan,
  scripted checks cannot replace independent blind-Agent records; D3-D7 remain
  unverified.
- **Kitty native screenshot capture**: BLOCKED by missing ImageMagick `convert`
  (`desktop_capture` ignored tests were not run); `scenario_matrix_kitty_with_native_capture`
  fails with `image_unavailable`. Kitty visible-text, cursor, grapheme matrix,
  resource, scenario and ownership tests passed under Xvfb. Font fixture for the
  visible-text matrix: `monospace` 12.0 resolving to DejaVu Sans Mono Book with
  Noto Sans Mono CJK fallback.
- **Nix/pre-commit gate**: Nix, `pre-commit`, StyLua and markdownlint-cli2 are
  unavailable in this environment. `cargo fmt --check`,
  `cargo clippy --all-targets --all-features -- -D warnings`, `git diff --check`,
  and the Python skill checks passed directly.
- **Two lib tests** fail only because the worktree path length exceeds Unix
  socket `SUN_LEN` in this environment; they are pre-existing path-dependent
  tests, not failures in the changed behavior.
