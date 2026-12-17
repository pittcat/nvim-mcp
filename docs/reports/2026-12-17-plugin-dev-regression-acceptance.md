# Plugin development regression plan — end-to-end acceptance

Date: 2026-12-17. Environment: Linux 7.0.0-43-generic x86_64, Neovim
0.13.0-dev-ac8459a, Python 3.12.3, rustc 1.99.0. mini.test upstream fixture:
`nvim-mini/mini.nvim` commit `40384662369322a4f7dfa9323f91e8b0b17b33f0`,
`lua/mini/test.lua` SHA-256
`d0aa28c1f46581c40edd382bab73af754c1390833a1b3f1b871ff568bffefbcc`,
BLAKE3 `d34743e60908a0ea1de461316ae739ea60bb1d01fb7a74c537ba5771e6379a9f`.

## Delivered units

| Unit | Commit | Scope |
| --- | --- | --- |
| U1 | `626e636` | Pinned upstream mini.test fixture, LICENSE/UPSTREAM, real new_set fixture, M01-M05/M18-M20 and source verification |
| U2 | `f1f69c2` | `mini_runner.lua` event protocol, scope file/suite/case/at_location, read-only run_id pagination, M06-M17/P01-P25 |
| U3 | `846e70b` | Process group + descendant kill/reap, shared deadline, bounded captures, canonical boundary checks, cleanup residuals, S/X tests |
| U4 | `a8c949e` | exploration/ui-testing references, PickerDemo normal control, V01-V30 tests, offline evaluator |
| U5 | `20a45a9` | mini-test/regression references, minimal_init/test_plugin/test_ui templates, G01-G25 checks, Rust template old/fixed test |
| U6 | `1be61ba` | Offline catalog registration, package script checks, setup/README docs, C01-C15 tests |
| U7 | this acceptance commit | `plugin_dev_oracle.py`, blind evaluation guide, CI deterministic acceptance step, final clippy/cleanup fixes, acceptance report |

## Verification run after the last edit

| Check | Command | Result |
| --- | --- | --- |
| Deterministic V/G/A checks | `python3 tests/plugin_dev_eval.py` | **25/25 passed** (PickerDemo headless smoke; G01-G25; template syntax; template placeholder rejection; A/V guidance tokens) |
| Deterministic E/oracle checks | `NVIM_MCP_BIN=target/debug/nvim-mcp python3 tests/plugin_dev_oracle.py` | **16/16 passed** (installs `nvim-plugin-dev` from the compiled binary, then 8 defect triggers, control pass, combined fail, independent revert/reinject, E01-E03, E04/E05 scorer calibration, E14/E15, exact inverse patches) |
| Full Rust suite | `NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost ./scripts/run-test.sh -- --show-output` | **471 passed, 0 failed, 2 ignored** (desktop-only ignored); exit 0 |
| Formatting | `cargo fmt --check` | passed |
| Linting | `cargo clippy --all-targets --all-features -- -D warnings` | passed |
| Offline distribution | `./scripts/check-skills-package.sh` | passed for Cargo crate/binary (package list, offline release build, installed bytes match, Lua checks 12 passed, install/conflict checks); Nix binary skipped because `nix` is not installed |
| Skill/tool name consistency | `cargo test --lib skills_only_name_existing_tools_and_parameters` | passed |

The full suite includes the Rust MCP experiment tests that spawn the compiled
`nvim-mcp` binary, create isolated experiments, exercise persistent UI and
mini.test runners, and destroy experiments (U1-U5: M/P/S/X/V/G groups plus
existing repository tests). No failures or new warnings remained.

Issues found and fixed during verification:

- U2 test flake: parametrized case selection matched `"2"` inside a random
  temp path; now selects by `args == [2]`.
- U3 security check: relative plugin test paths now re-check the canonical
  boundary after symlink resolution (S10).
- Clippy: collapsed `if` chains, removed redundant closures, shrank
  `CleanupReport` below the large-error threshold (residual directory path is
  reported in cleanup `notes`; residual PID remains a field), and fixed the
  pre-existing unused Linux-only re-export.
- U7 scorer calibration: control reports with hidden-defect findings are
  rejected as false positives; async race test yields scheduled callbacks
  before reading the final state.
- Adversarial review (post-acceptance): skip calls in `pre_once`/`post_case`/
  `post_once` were being counted as skips by the wrapper even though upstream
  swallows them; the wrapper now marks a skip only during `Executing test`
  (pre_case is re-raised there by upstream). Relative `project_dir` matching
  two plugin roots now reports ambiguity instead of picking the first.
  Tampered mini.test source, path-like `run_id`, and legacy Lua failure
  summaries with exit code zero are covered by an explicit adversarial Rust
  test; the scorer now also rejects test records missing assertion/case
  metadata, and unedited templates fail explicitly in `plugin_dev_eval.py`.

## Requirement and check coverage

| Group | Where verified | Result |
| --- | --- | --- |
| M01-M05, M18-M20 | `experiment_tests::test_u1_*`, `tests.rs` unit tests | verified |
| M06-M17, P01-P25 | `experiment_tests::test_u2_mini_*`, `tests.rs` event parser unit tests | verified |
| S01-S20, X01-X15 | existing sandbox tests plus `experiment_tests::test_u3_*` | verified for the covered cases; X14 residual path is in cleanup notes |
| V01-V30 | `experiment_tests::test_u4_picker_*` + `plugin_dev_eval.py` smoke | verified on normal control |
| G01-G25 + adversarial | `plugin_dev_eval.py` (25 checks) + `test_u5_templates_*` + `test_adversarial_*` | verified deterministically |
| C01-C15 | skills_catalog/skills_cli/skills_install tests + `check-skills-package.sh` | verified for Cargo artifact; Nix artifact unverified |
| E01-E03, E06-E15 | `plugin_dev_oracle.py` using the installed skill from the binary (defect matrix, old/fail→fixed/pass→reinject, standalone CI red, scorer rejections) | verified deterministically |
| E04/E05 real Agent blind run | isolated evaluation container per `docs/skills/plugin-dev-evaluation.md` | **not run in this workspace** |
| A01-A20 Agent exploration | real history-free Agent sessions | **not verified here**; the skill guidance checks only cover documented rules |

## Blind evaluation status and limits

The oracle verifies that all eight hidden defects (V02, V06, V11, V15, V19,
V22, V26, V29) trigger wrong outputs on the combined variant, that the normal
control passes all assertions, that each revert patch independently restores
behaviour, and that the scorer accepts a calibrated complete report while
rejecting missing evidence, forged empty-set success, early reveal, budget
overrun, low discovery, incomplete fixes, false positives, invalid test
attribution and unstable tests.

A genuine E04/E05 blind result (discovery ≥ 7/8, fix 100%, false positives 0%,
test validity 100%, stability 5/5) requires a separate history-free
evaluation container without this plan, scoring scripts, defect patches or
past sessions, as specified in `docs/skills/plugin-dev-evaluation.md`. It
cannot be claimed from CI or from the deterministic oracle run. Similarly,
A01-A20 real Agent behaviour and the Nix package artifact remain unverified in
this environment and are recorded as gaps rather than passes.
