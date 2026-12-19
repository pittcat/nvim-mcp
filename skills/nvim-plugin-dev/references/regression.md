# Double-version regression verification

A passing test on the fixed tree does not prove it detects the original
defect. Every confirmed fix is delivered with a project test validated on
both the old and fixed versions (KTD5).

## 1. Freeze materials

1. Before editing, save read-only baseline materials of the old tree,
   including uncommitted/dirty files that define the reproduced behavior.
2. After fixing, record the fixed tree revision and diff. Keep the same new
   test file, helper files, approved screenshot baselines and offline
   dependency list for both sides.
3. Construct two temporary project copies from the frozen old and fixed
   trees and overlay those identical materials. Compute and compare the test
   file hashes; differing expectations or helper files are rejected before
   scoring rather than "verified".

## 2. Verify each side independently

For each tree in a fresh process:

1. Check the target module loads from the tree under test (module source is
   inside that tree; no host-installed fixed version on `runtimepath`).
2. Run the new test file with the standalone entry from the project root:
   `python3 tests/plugin_dev_eval.py` is the offline template/artifact check;
   the project's own command is
   `nvim --headless -n -i NONE -u tests/minimal_init.lua -c "lua require('mini.test').run_file('tests/test_<name>.lua')"`.
3. Parse failures by identity (case name, assertion/kind, reason), not only
   counts. Classify the outcome:

| Old tree | Fixed tree | Decision |
| --- | --- | --- |
| fails for the original assertion reason | passes | accept the regression |
| passes | passes | reject: empty assertion or not reproducing |
| fails at load/startup (missing dependency) | passes | reject as a valid red; fix the environment first |
| another case fails, target passes | passes | reject: wrong attribution |
| fails for another assertion | passes | reject: reason does not match |
| either side incomplete or empty | any | reject until both complete |

4. The regression test must pass on the fixed tree in a fresh process and the
   full existing suite must have no new failures compared with the baseline.
   Compare failures by identity so a same-count replacement of failures is
   still detected as added/removed. Preserve pre-existing failures and report
   them; do not hide them or claim a full green suite.
5. Run the same test in five fresh processes (or the project's required
   repetition) and require consistent results.
6. For multiple fixed issues, restore each original behavior separately and
   confirm its corresponding test fails for the matching reason while the
   other regression tests stay passing.

## 3. Project integration

- Prefer the project's existing test entry. If it has tests already, add the
  new `mini.test` file without migrating or rewriting existing Plenary tests;
  verify both entries independently.
- Never overwrite user files. If a same-named test exists, create a new test
  file/case with a unique id (case identity includes the file path) and keep
  the old assertions.
- A new project gets the standalone headless entry and offline dependency
  convention from `references/mini-test.md`; an existing project keeps its
  own entry points.
- Tests must not require MCP, the agent, absolute paths or network access.
- Reject tests that read version numbers to manufacture a failure; restore
  the actual behavior and re-verify.

## 4. Evidence

Record: old and fixed revisions, dirty-file handling, test/helper hashes,
module source check, per-side exit codes and structured failures, full-suite
baseline/result, five-run consistency, restored-defect checks, cleanup and
any coverage limitation. Screenshot baselines follow the candidate/approval
rules in `references/mini-test.md`.


## 5. Live capture drafts as regression input

Error capture is redacted before it leaves the target: keep error codes, safe
locations and counts instead of raw message text. A transient UI or shortcut
fault can become a regression input through the
reviewable draft flow. Start `debug_session` with the smallest scopes that
observe the fault (for example `events`, `keys`, `ui` and optional `errors`),
reproduce the user action, and call `action: "draft"` over the bounded range.
Review `steps`, `step_events` and `candidate_assertions`; never treat the draft
as already executed. Any gap — evicted, truncated or target-queue-overflow records, missing or
evicted UI frames, paste/terminal or insert-mode input, synthetic keys,
unmatched or recursive mappings, error-log text or non-replayable call
evidence — is evidence that the draft cannot auto replay. `debug_reproduce_issue`
refuses a draft with gaps using `draft_gaps_blocked` before running a step; do
not silently weaken assertions, strip gaps, or execute log text as a command.

Execute a gap-free draft only in an isolated experiment after confirming the
plan trust digest. Pass the draft steps unchanged plus a `draft` object with
`session_id`, `draft_hash`, `config_digest` (the executing experiment plan's
current `trust_digest`) and `confirm: true`. Missing confirmation returns
`confirmation_required`; changed configuration returns
`configuration_changed`; changed, tampered, expired or cleared draft steps
return `draft_changed`, `draft_not_found`, `authorization_expired` or
`session_closed` before execution; authorization is rechecked at validation
and at execution admission. A replay timeout
stops at the failed step and reports its index/status without running later
steps. For a fix proof, run the same draft against the original failing
version, the candidate fixed version and a reverted version, plus a normal
control input/width that must pass on all three; only matching old failure,
fixed pass and reverted failure counts as proof. Destroy every experiment and
record its cleanup receipt. Read `references/live-debug.md` and
`references/lua-runtime-debug.md` when those references are installed with
this skill.
