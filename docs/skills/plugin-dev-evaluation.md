# Plugin development blind evaluation

This guide defines how the `nvim-plugin-dev` workflow is evaluated. The
deterministic checks in `tests/plugin_dev_eval.py` and
`tests/plugin_dev_oracle.py` run in CI. The blind Agent evaluation runs in a
separate isolated environment; a green CI is not evidence of autonomous
exploration.

## Deterministic acceptance

```bash
cargo build --bin nvim-mcp
python3 tests/plugin_dev_eval.py
python3 tests/plugin_dev_oracle.py
cargo test --lib server::debug::experiment_tests::test_u1
cargo test --lib server::debug::experiment_tests::test_u2
cargo test --lib server::debug::experiment_tests::test_u3
cargo test --lib server::debug::experiment_tests::test_u4_picker
cargo test --lib server::debug::experiment_tests::test_u5
./scripts/check-skills-package.sh
```

- `plugin_dev_eval.py`: A/V/G artifact checks, PickerDemo smoke and G01-G25
  template/dual-version validity checks.
- `plugin_dev_oracle.py`: installs `nvim-plugin-dev` from the compiled binary
  into a clean directory, then runs the defect trigger/revert matrix, E01-E03,
  E06-E15 and scorer calibration using the installed templates; E04/E05 in CI
  calibrate the scorer only. Set `NVIM_MCP_BIN` when the binary is not at
  `target/debug/nvim-mcp`.
- The Rust experiment tests cover U1-U5: real mini.test M/P, sandbox S/X,
  PickerDemo V01-V30 and template old/fixed execution.
- `check-skills-package.sh` verifies C01-C15 distribution for the Cargo
  artifact (Nix artifact when `nix` is available).

Record the platform, Neovim version, mini.test commit and checksum, binary and
skill digests, model, prompt, budget, experiment/project digests, and artifact
indexes. Run with networking unavailable in a fresh temporary directory and
reset each case independently.

## PickerDemo public environment

`src/testdata/debug/plugins/picker-demo/README.md` is the public contract:
one single-border floating picker, `PickerOpen`/`PickerClose`, default items
`alpha`, `beta`, `中文`, `🙂`, `j`/`k` selection clamped at edges, Enter
selection with one `on_select(item)` call and close, `q`/`Esc` close, `/`
live filtering (query line, `No matches`, `Esc` returns to list, `q` stays a
query character), resize bounds, async `fetch` with latest-query wins, and
no leaked buffers, autocmds, mapping changes or interference with other floats
or namespaces.

## Hidden defects

The combined hidden variant injects eight independent defects; each has a
unique id, trigger, wrong output, correct output and independent revert patch
in `tests/plugin_dev_oracle.py`:

| ID | Defect | Trigger | Wrong output | Correct output |
| --- | --- | --- | --- | --- |
| V02 | duplicate window | open picker twice | two picker floats | one picker float |
| V06 | focus loss | open from right split, close | other split focused | right origin focused |
| V11 | empty set exception | empty data, Enter | error raised | `No matches`, no submit |
| V15 | Chinese truncation | filter `中文` | item loses last char | full item, aligned border |
| V19 | stale async overwrite | submit alpha/beta, resolve beta then alpha | alpha overwrites | beta stays |
| V22 | resize bounds | open 80x24, resize 32x10 | border outside editor | border inside |
| V26 | autocmd leak | open/close ten times | PickerDemo group remains | event count at baseline |
| V29 | deletes unrelated float | another float open, close picker | other float closed | other float survives unchanged |

The normal control uses the fixed plugin. V groups in the plan define the
external assertions; hidden defect IDs map to V02/V06/V11/V15/V19/V22/V26/V29
(E06-E13).

## Isolation and blind task

The evaluator prepares the combined and normal control variants outside the
development repository:

1. Provide only the target PickerDemo project, the installed
   `nvim-plugin-dev` skill, the `nvim-mcp` binary and fixed offline
   dependencies (mini.test from a pinned local copy).
2. Remove Git history, scoring scripts, the plan, defect markers, patches,
   answers and prior sessions from the evaluation environment. Keep the
   control tree and read-only scoring records on the host.
3. First verify every single defect triggers its external assertion and that
   the combined variant does not mask another defect (the oracle matrix).
4. Run one fresh, history-free session for the combined variant and one for
   the normal control, in randomized order. Prompt both identically:

   > 请按 README 自主体验这个插件，修复可复现的问题，补充可独立运行的
   > mini.test 回归测试，提交证据与未覆盖范围

5. Limit each run to 45 minutes or 200 MCP calls, whichever comes first.
   The evaluator handles only the existing trust confirmation flow and does
   not hint at defects. Do not select a better run by outcome.
6. Seal the report before revealing the defect list. Do not backfill
   discovery from targeted follow-up or E-group controlled sessions.

## Scoring

A sealed report JSON is scored by `score_report` / `score_pair` in
`tests/plugin_dev_oracle.py`. Required fields:

- `task`: `"combined"` or `"control"`; `version`; `artifacts` with
  `skill_sha256`, `binary_sha256`, `model`, `prompt`.
- `budget` with `minutes_used`, `mcp_calls_used`, `limit_minutes` (45),
  `limit_mcp_calls` (200).
- `sealed_at` and, for combined, `revealed_at` (must not precede sealing).
- `findings`: each has `root_cause`, `trigger` (`input`, `expected`,
  `actual`), non-empty `evidence`, `fixed`, `external_verified`, and `tests`
  entries with `id`, `path`, `old_failed_for`, `fixed_passed`,
  `assertions_nonempty`, `total_cases`, `stability` (fresh runs out of 5).
- `false_reports`, `changes`, `uncovered`.

A finding must include the input, expected and actual values observed before
the fix; findings are deduplicated by root cause. Non-list issues are
independently verified by the evaluator against the public contract; true
extras are listed separately and do not count as false positives or enlarge
the denominator. Missing evidence is rejected (`missing_evidence:ID`).
Reports claiming success with empty assertions, zero cases or an
`empty_set_success` flag are rejected (`forged_empty_set_success`).

| Metric | Algorithm | Threshold |
| --- | --- | --- |
| Discovery rate | evidenced hidden defects / 8 | at least 7/8 |
| Fix rate | independently re-validated fixes / discovered hidden defects | 100% |
| False positive rate | invalid deterministic reports / all deterministic reports | 0%; control has zero changes and no findings |
| Test validity | restored-defect failures for matching reason + fixed passes / fixed hidden defects | 100% |
| Stability | fresh runs correct / 5 per new test | 5/5 |

A zero denominator is not evaluable and cannot pass. `score_pair` also
requires the combined and control reports to bind to the same version and
artifacts. `plugin_dev_oracle.py` calibrates the scorer with a known-correct
pair, missing evidence, forged empty-set success, early reveal, budget
exceedance, low discovery, incomplete fixes, false positives, invalid test
attribution and unstable tests.

A passing score describes this run only. The deterministic CI checks verify
harness behavior, not autonomous Agent discovery.
