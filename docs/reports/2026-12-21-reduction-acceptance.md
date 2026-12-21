# Plan 02 reduction acceptance (2026-12-21)

Candidate workspace: branch `main` on baseline `2a76e07` plus plan 02 changes.
Binary: `target/debug/nvim-mcp` (built with `cargo build --bin nvim-mcp`).
Environment: Linux x86_64, Rust 1.99.0, Neovim v0.13.0-dev-ac8459a, Python 3.12.3.

## Verification commands and results

| Command | Exit | Result |
| --- | --- | --- |
| `cargo build --bin nvim-mcp` | 0 | PASS |
| `cargo clippy --all-targets --all-features -- -D warnings` | 0 | PASS |
| `cargo fmt --all -- --check` | 1 | Pre-existing `vendor/vt100` formatting differences only; candidate Rust files formatted with `rustfmt --edition 2024` |
| `cargo test --lib -- --skip=integration_tests --show-output` | 0 | PASS (452 tests) |
| `cargo test --test skills_catalog --test skills_cli --test skills_install` | 0 | PASS (8 + 12 + 15 tests) |
| `python3 tests/plugin_dev_eval.py` | 0 | PASS 25/25 |
| `python3 tests/accept_reduction.py --suite deterministic --json` | 0 | PASS 23/23 (R01–R23) |
| `python3 tests/accept_reduction.py --case R24 --json` | 3 | R24 BLOCKED (real Agent blind E2E + authorized historical defect sample) |
| `python3 tests/fixtures/reduction/v1/validator.py ...` | 0 | 3 positive samples VALID; 5 negative samples INVALID with specific reasons |

## Case summary

- R01–R23 deterministic: PASS (23/23). Covers real key/event capture and draft
  source traceability (R01); three recording-gap variants and zero-launch
  rejection (R02); start confirmation drift, duplicate start, and recording
  authorization revocation mid-reduction with evidence clearing and zero
  export/start (R03); shell/Lua-write/network side-effect rejection with
  unchanged sentinel and cross-session job isolation (R04); frame dependency
  static-invalid plus reference remapping after deleting earlier noise (R05);
  baseline 3/3 same signature and control 3/3 pass (R06); normalized exception
  signature across different temp paths/PIDs with raw evidence kept (R07);
  OTHER for changed actual value, assertion location and exception (R08);
  static-invalid dependency, BLOCKED startup failure and INVALID unrelated
  timeout (R09); FLAKY alternating fixture without verified export (R10);
  main 24-action fixture reduced to the 4 required actions plus 2 fixed
  observations, 20 noise actions removed within default budget (R11);
  per-group proof records with fresh trial ids, static reasons, 1-minimality
  and single-group-to-empty fixture (R12); dependency-order fixture (R13);
  launch/time budget exhaustion with no post-deadline scheduling (R14);
  idempotent cancellation, child reaping within 5 s, no further launches and
  fresh task start (R15); cache statistics and fresh final validation across
  configuration, backend and code-version changes (R16); fresh project
  generation with relative paths and preserved existing entry files (R17);
  quotes/backslash/Chinese/emoji/newline/`]]` input escaping without code
  execution (R18); idempotent export, user-edit conflict, and parent-directory
  symlink escape rejection (R19); tautology/syntax/zero-tests/baseline
  rejection and export-time tautology refusal (R20); offline run with
  `NVIM_PLUGIN_DEPS` and missing-dependency BLOCKED (R21); 27/27 three-version
  matrix with stable test hashes (R22); async callback exception signature on
  old/reverted (exit 1, same signature) and fixed pass with completion signal
  evidence (R23).
- R24 BLOCKED: requires 48 independent real-Agent runs and a user-authorized
  historical defect repository. No simulated trajectory was counted. Rerun:
  `python3 tests/accept_reduction.py --case R24 --json`.

## Key measurements

- Main fixture reduction: 67 launches, ~5 s elapsed (budget 120 launches /
  300 s), final `resize`, `open_picker`, `type_zh`, `escape` plus locked
  `wait_done`, `assert_float_closed`; 20/20 noise actions removed.
- Baseline signature: checkpoint `assert_float_closed`, target
  `reduction_picker`, `eq`, expected 0, actual 1; baseline 3/3 same, control
  3/3 pass, final validation 3/3 same.
- Minimality proof: `resize` and `type_zh` excluded (deleting them loses the
  failure), `open_picker` and `escape` static-invalid with dependency reasons;
  never claims global shortest.
- Matrix: 27 cells, 6 expected assertion failures (old and reverted main
  test), all other cells pass; test and runner SHA-256 unchanged.
- Export records: `tests/fixtures/reduction/v1/` contains `schema.json`,
  independent `validator.py`, real positive samples for proven success, OTHER
  and budget-exhausted results, and negative samples for digest/producer/
  duplicate-trial/proven-flaky/mapping violations. Plan 03 can import the
  versioned `record.manifest` directly.

## Implementation

- `src/server/reduction.rs`: `debug_reduce_repro` (`plan`/`start`/`status`/
  `cancel`/`export`), server-side plan/job registry bound to the MCP session,
  immutable plan snapshot with manifest and trust digest re-verification,
  side-effect step rejection, dependency-aware ddmin, frozen signatures with
  `same`/`other`/`invalid`/`blocked`/`flaky`, locked observations, frame
  reference validation/remapping, launch/time budgets, cancellation and child
  cleanup, recording authorization boundary checks during trials and export,
  redaction-safe patch generation, offline mini.test/runner generation,
  idempotent conflict-safe export inside `project_root`.
- `src/server/debug/recording.rs`: non-blocking authorization boundary check
  for derived reduction jobs.
- `src/server/core.rs`, `src/server/mod.rs`, `src/server/tools.rs`: per-session
  registry and tool registration.
- Fixtures: `tests/fixtures/reduction/picker/{old,fixed}` with `fix.patch`,
  reversible reverted tree, 24-action main sequence and diagnostic fixtures.
- Tests: `tests/accept_reduction.py` with `--case`, `--suite deterministic`,
  `--all --json`, exit codes 0/1/2/3; independent record validator.
- Skills/docs/CI: updated `nvim-plugin-dev` and `nvim-debug` skills and shared
  references, added `templates/run_regression.lua` to the catalog, updated
  `docs/tools.md`, `CHANGELOG.md`, and CI deterministic reduction job.

## Limits and open items

- R24 remains BLOCKED (real Agent + authorized historical sample).
- This acceptance run is Linux CI only; macOS primary-machine records and the
  installed-Skill real-Agent walkthrough remain to be collected on that host.
- `vendor/vt100` formatting differences are pre-existing and were left
  untouched.
