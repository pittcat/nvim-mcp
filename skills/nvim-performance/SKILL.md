---
name: nvim-performance
description: Measure Neovim startup, callback and Lua cost in an isolated instance, or narrow a stable failure to a plugin set. Use for slow startup, a plugin that is suspected of costing time, or a reproducible conflict between plugins. Do not use for read-only diagnosis of a live instance (use nvim-debug) and do not attribute an undecided bisect result to one plugin.
---

# Performance and plugin conflicts

This skill measures an isolated copy and reports what the sample supports. It
never instruments the working instance.

Read `references/connection-safety.md` first, especially the trusted
configuration rule. For remote hosts or connection operations read
`references/connection-operations.md` before acting. For runtime hook
ownership, JIT flush cost and snapshot latency boundaries read
`references/lua-runtime-debug.md`.

## Measure

1. **Plan and create an experiment.** Follow `nvim-plugin-dev` steps 1 to 3:
   `debug_sandbox` with `action: "plan"`, then `action: "create"` with
   `confirm_trusted: true` and the plan's `trust_digest` when the plan
   requires confirmation. Keep the `experiment_id`. If the configuration
   changed, a new plan and digest are required.
2. **Choose measures.** Call `debug_profile` with `experiment_id` and one or
   more `measures`:
   - `startup`: cold and warm start-up samples;
   - `callbacks`: per-event callback counts and times, keyed by registration
     ID, the event that actually fired, and the definition;
   - `lua`: Lua heap before and after the steps.
3. **Use enough samples.** `samples` defaults to 3 and must be 1–10; explicit
   values outside that range are rejected before any instance starts. Use the
   same configuration and the same step list for every sample. Report the
   median, not a single run.
4. **Separate cold from warm.** A warm sample reuses the saved seed. If the
   seed cannot be saved, later samples are labeled `cold` and a warning is
   reported; do not present them as warm.
5. **Report coverage.** Keep `warnings`, `what was not covered`, unmatched
   attribution recorded as `unknown`, and the plugin attribution lists
   `callbacks_by_plugin` and `startup.by_plugin`. Attribution extracts a
   recognizable source path and matches it against copied or linked plugin
   roots by path components and longest prefix, so `plugin-1` never matches
   `plugin-10`; unmatched internal events and inline callbacks stay
   `unknown`. Startup `self_ms` uses the third numeric column on sourced
   lines (the second includes sourced time; two-column lines use the second),
   and unparsable timing lines are excluded from `self_total_ms`, which must
   match the per-entry and per-plugin sums. Do not extend a conclusion beyond
   the measured measures.
6. **Clean up.** Destroy the experiment and report any residue.

## Capture hooks and baseline discipline

Stop any live `debug_session` call tracing or `debug_breakpoint` hook before
measuring a performance baseline, and report the shutdown/cleanup state. Hook
installation flushes LuaJIT compiled traces (`jit.flush`) and carries explicit
overhead; record that cost rather than comparing a hooked run with an
unhooked baseline. If another profiler or tool owns the Lua hook, accept
`hook_conflict` and do not install a competing hook; a mid-capture
`hook_replaced` gap means collection stopped. Breakpoint snapshots are
non-blocking and auto-continue, but still copy bounded values on each hit;
measure snapshot hit latency separately and never claim pause-free means
zero cost. When capabilities are absent on an older backend/plugin, report
the limitation and use static timing or sandbox profiling instead.

## Trace ownership

A `debug_trace` record belongs to the session and instance that created it.
Record the `connection_id` and PID with every trace. Disconnecting or
replacing the connection ends its traces: report them as interrupted, do not
resume sampling on the new connection, and do not mix samples from different
generations in one median. Start a new trace only after the new instance has
been identified and its environment re-read.

## Plugin conflicts

Use `debug_bisect_plugins` only when all of the following hold:

- the failure is stable and reproducible;
- `steps` contain at least one `assert`;
- every trial can be compared against the same baseline assertion.

Call `action: "start"` with `experiment_id`, `plugins`, `steps`, `budget`
(default 32; explicit values must be 4–512 and out-of-range values are
rejected before starting any job or instance) and `timeout_ms`. The response
returns a `bisect_id`; save it. Start does not return the final result.

The verification report's four-trial experiment only completed the baseline,
and the single-plugin example used budget 16 with 7 actual trials. Do not
promise a universal minimum budget from those runs; report the budget used
and the trials actually run.

Poll and cancel with that `bisect_id`, not the `experiment_id`:

- `action: "status"` with `bisect_id` (poll without blocking the conversation)
  until the returned `bisect.status` is final;
- `action: "cancel"` with `bisect_id` when the user stops the work. The reply
  only means `cancel_requested: true`; poll `status` again until the job
  reaches a terminal state, then report that state and the cleanup result.
- If the configuration or plugin set changes, confirm trust again before the
  next `start`; the old confirmation is bound to the previous plan digest.

Accept a result only when it is a verified local minimum with single-plugin
results and a trial log. Treat these as undecided, not as a plugin finding:

- `inconclusive` because the failure identity was unstable;
- `inconclusive` because the configuration could not be filtered into plugin
  trials: `custom` and `user_config` experiments load their configuration as
  a whole. Start from `bisect` mode with an explicit plugin list; if needed,
  verify the `clean`/`minimal` plus explicit-plugin path separately;
- a trial that failed on a different assertion than the baseline;
- an invalid trial caused by a plugin load error;
- an exhausted budget.

Every trial runs in a fresh instance; background jobs and their sandboxes are
released when the session closes. Report that cleanup when it matters.

## Interaction pauses and elapsed time

Read `references/interaction-state.md` when a measured step can pause on a
prompt. Monitored `exec_lua` and `execution_status` report elapsed time
together with editor samples and action evidence. Keep observed interaction
intervals separate from total elapsed time: a `waiting_for_input` sample
proves the editor was waiting at that timestamp, not that the plugin spent
CPU time there. Never subtract an inferred interaction interval from total
time and call the remainder plugin CPU time. If probe samples are missing or
timed out, report unknown. A timed-out or `result_unknown` execution cannot
be reported as a completed measurement. Use direct experiment `auto_dismiss`
only when the exclusive UI and authorization requirements in the reference
hold, and report the action evidence with the sample.

## Output

- The experiment ID, mode and PID.
- For any trace, the owning `connection_id` and PID, and whether a disconnect
  interrupted it.
- Measures used, sample count, and cold/warm labeling.
- Medians, not single samples.
- Attribution with `unknown` kept separate.
- Coverage limits and warnings.
- For a bisect: `bisect_id`, verdict, single-plugin results, trial log, budget
  use and whether the result is undecided.
- Cleanup result for the bisect job and for the experiment, reported
  separately.

## Limits

- Timing on a busy machine is noisy; the median of a small sample is an
  indication, not a benchmark.
- Only experiment instances are instrumented.
- Startup cost is not the same as runtime cost; do not generalize one to the
  other.
- An undecided bisect result must not be reported as "plugin X is the cause".
- The reported example budgets are observations of individual runs, not a
  general minimum; budget exhaustion is a limit of the evidence, not proof
  that no plugin causes the failure.
