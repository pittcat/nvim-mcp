# Exploratory plugin behavior workflow

Use this reference when the task is "find out what this plugin does wrong"
rather than verifying a known bug. The goal is reproducible behavior evidence,
not a list of guesses.

## 1. Read the contract and set the budget

1. Read the plugin's public contract first: README, help files, command
   descriptions, existing tests and public API docs. Note the expected normal
   behavior, supported commands, data inputs, sizes and lifecycle.
2. Record a baseline before changing anything: plugin revision (commit or
   diff summary), existing test results, clean working instance state and
   experiment ID. A healthy control run tells you which failures are
   pre-existing.
3. Before exploring, write down the budget (wall-clock time and MCP calls;
   default guidance 45 minutes and 200 MCP calls, or the user's limit) and the
   behaviors you intend to cover: normal flows, boundaries (empty input,
   first/last item, narrow dimensions, long/wide text), error paths and
   lifecycle (open/close repeatedly, focus, leaked buffers/autocmds/floats).
   Stop when either the budget or two consecutive clean passes over the
   planned area are done, and list what remains untested.

## 2. Work only in a confirmed experiment

Plan with `debug_sandbox` (`mode: "custom"`, explicit `plugin_dirs`, default
`copy`), show the plan to the user and create it only with
`confirm_trusted: true` plus the exact `trust_digest`. Never send exploratory
input to the working instance. `copy` isolates edits; `link` shows the dirty
working tree immediately and must be reported as `isolation_not_guaranteed`.
Network stays disabled unless explicitly allowed.

## 3. Observe behavior, not delays

- Use a persistent UI experiment (`ui_backend: "persistent"`, explicit
  `cols`/`rows`) and wait for the UI to flush. Read the first complete frame
  before judging layout.
- Drive the plugin with `keys`/`lua` steps, then wait with `screen_wait` for a
  new frame or the expected content/state change (`text_present`,
  `text_absent`, `changed`, `next_refresh`, `idle`). A fixed delay is not a
  completion proof; do not judge success from a stale frame.
- Prefer semantic probes (`window`, `complete`, `extmarks`, `statusline`,
  `screen`, `floats`) and callbacks/counters over screenshots. Use
  `screen_diff` to compare before/after and to find leftovers after close.
- Save the frame IDs, query values, callback counts and failure frames as
  evidence. Record a query result with its source.
- A visual theme/preference with no contract basis is not a defect. If the
  README and an existing test disagree, report the conflict and keep the
  current assertion until the user decides.

## 4. Classify and minimize

For every suspect behavior:

1. Replay it twice from a clean instance (cold start). A one-off flicker that
   does not reproduce is an open question, not a confirmed defect. Fixes
   cannot be claimed without a reproduction.
2. Minimize the input: remove one step at a time and rerun with the original
   assertion each time. If removing a step breaks the reproduction, restore
   it as a necessary prerequisite. Keep the shortest stable input.
3. Merge multiple operations that share one root cause into a single finding
   while keeping each trigger input. Keep independent defects separate.
4. After fixing one root cause, continue checking the remaining planned
   behaviors. If a fix introduces a new failure, run the full suite, locate
   the regression and do not declare completion.
5. Compare cold start against reload. A fix that only works after reload is
   not fixed; trust the cold-start result.
6. Report unrelated baseline failures with their original names and source.
   Do not hide them.

## 5. Fix and prove both sides

Edit the plugin source, then replay the same minimal input and original
assertions. Convert the reproduction into a project test (see
`references/mini-test.md` and `references/regression.md`) and verify it fails
on the old version for the original reason and passes on the fixed version in
a fresh process. Re-run the whole existing suite and record its result.

## 6. Report and clean up

Report: experiment ID/mode/source, baseline and final revision, contract
source, operations, waits, expected vs actual, evidence frame/query IDs,
confirmed findings merged by root cause, unresolved questions, remaining
untested behavior, fix diff, old/new regression results, full-suite result
and cleanup. Destroy the experiment (`debug_sandbox` `action: "destroy"`) and
confirm `cleanup.process_reaped` and `cleanup.directory_removed`; report any
residual PID or directory. Never claim a behavior was verified if the
experiment could not run the assertion.
