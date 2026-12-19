# Lua runtime tracing, breakpoint snapshots and replay (P1)

This guide covers the P1 runtime tools for narrowing a fault to actual Lua
code: scoped call tracing, non-blocking line breakpoint snapshots, frozen
stack reads and confirmed replay. It complements the live-capture guide when
that reference is distributed; static probes and `debug_trace` still come first
when they answer the question.

## Advertise only implemented capabilities

Read the live tool schema and target capabilities before promising a P1
feature. A capture session publishes `calls` and `variables` only when both
the server and the target plugin implement them. Do not request `calls` or
`variables` on an older server or plugin: report which capability is missing
and fall back to already-authorized read-only probes, `debug_trace` or
`debug_snapshot`. `debug_breakpoint` and `debug_stack` belong to the same
schema generation; do not simulate them with arbitrary `exec_lua` hooks.

Interactive DAP pause, stepping, watch expressions and multi-language
debugging remain P2 research. This skill never promises a paused working
instance. Breakpoint hits copy bounded state and immediately continue; the
editor stays editable.

## Authorize the smallest runtime scope

Call tracing is limited to explicitly authorized files or source roots, and
breakpoint variables are limited to an explicit name allowlist with sensitive
names denied. Use a disposable experiment from `nvim-plugin-dev`, or a live
capture session whose target and scopes were confirmed by the local user. Do
not widen a live capture grant by editing filter fields, injecting approval,
or reusing an old `session_id`/`handle_id` after reconnect. A revocation,
expiry, generation change or cleared session makes reads fail without cached
hits, values or frames.

## Call tracing and hook ownership

- Start a call-tracing capture only with explicit `calls` scope and the
  narrowest authorized file or root. Only configured files are traced; a
  same-named copy outside the scope must produce zero events.
- Each trace reports `call_enter`/`call_return` pairs with a real source
  identity, line and duration where available. Nested and recursive calls
  increase depth; caught exceptions and tail calls emit `call_incomplete`
  without invented durations or parent correlations.
- Source identity is the actual loaded chunk path, canonical/symlink state
  and loaded version. A file changed after observation, a dynamic string
  chunk or a path outside the allowlist reports `verified: false` and an
  explicit reason (`modified_after_observation`, `changed_since_capture_start`,
  `dynamic_chunk`, or unknown); never guess a source line from a nearby file.
- Only one Lua hook owner is allowed. If another tool already installed a
  hook, stop with `hook_conflict` and leave its hook, mask, count and callback
  untouched. If an external tool replaces the hook during capture, report
  `hook_replaced` as a coverage gap rather than assuming collection continued.
  Removal restores only our own hook; never overwrite another listener.
- LuaJIT compiled traces can skip hook events. The runtime calls `jit.flush()`
  at hook install (and when upgrading to line hooks) and reports `flushed_jit`
  with the cost. Do not hide that overhead; see `nvim-performance` for checking
  hook overhead or disabling collection before measuring a baseline.

## Breakpoint hits and frozen stack reads

- Enable breakpoints only with the `variables` scope, authorized file/root,
  explicit variable names and bounded `max_hits` (default 1, maximum 5).
  Unauthorized fields fail with `unauthorized_variable`; sensitive names
  (including nested `token`, `apiKey`, `private_key` and similar normalized
  spellings) fail with `denied_variable` or are removed without returning a
  value.
- Authorized files and roots are fixed to canonical real paths at approval
  time. A symlink inside an authorized root that points outside, a directory
  symlink that escapes, a same-prefix sibling directory or an unresolvable
  path is rejected with `path_outside_scope`; the hook never expands directory
  string prefixes or resolves symlinks itself. Only explicitly authorized
  aliases are bound.
- A breakpoint binds to an executable line and a verified source. Reject
  `path_outside_scope`, `line_out_of_range`, `non_executable_line`,
  `source_changed` and `hook_conflict` distinctly. A line that is blank,
  comment-only or a declaration cannot be hit. If the bound file is modified
  and reloaded, the hit is marked `source_changed` / `valid: false`, the
  breakpoint is removed and `debug_stack` refuses that hit even if `list` was
  never called; other breakpoints keep working.
- On each hit the target copies bounded frames, locals and upvalues before
  execution continues. Only frames whose source is an authorized real file
  are read; dynamic chunks and frames outside the scope keep only safe
  location metadata and a `restricted_reason`, with no locals, upvalues or
  chunk text. Nested denied keys are stripped before any copy or reference is
  created. Values are frozen snapshots, not live tables or expressions:
  cyclic and repeated references keep explicit markers, long strings are
  bounded, and metamethods (`__index`, `__tostring`, `__len`, `__pairs`) are
  never invoked. After a hit, the user can edit the working buffer normally;
  no Agent resume is required.
- Read hits with `debug_stack` (`frames`, `scopes`, `variables`) using the
  `hit_id`, `frame_id` and `ref` references returned by the hit. References
  are bound to the hit and scope; cross-frame or forged refs fail
  `invalid_ref` without data. Hits beyond the bounded store return
  `hit_evicted`; never reconstruct a missing value from assumptions. The
  server re-applies frame/file/field filtering to the returned copy so a
  stale or tampered target snapshot cannot widen the scope.
- `max_hits` auto-completes and removes the breakpoint after the configured
  number of hits. `list`, `remove` and `clear` are explicit; a file change
  reported by `list` removes the stale breakpoint and warns instead of
  returning stale line evidence.

## From runtime evidence to verified replay

Turn evidence into a reviewable draft with `debug_session` `action: "draft"`
or read the recorded sequence and its gaps. Review `steps`, `step_events`,
`ui_evidence`, `candidate_assertions` and `gaps` before execution: evicted or
target-queue-overflow events, missing or evicted UI frames, raw typed input,
paste/terminal input, unmatched or recursive mappings, error-log text and
non-replayable call evidence must remain explicit gaps and block automatic
replay with `draft_gaps_blocked`. UI assertions use only bounded frames pinned
to the requested receive range; never borrow a later screen. Error logs are
redacted evidence, never commands.

Execute only a gap-free draft in an isolated experiment with
`debug_reproduce_issue`, passing the exact draft `steps` and a `draft`
confirmation object (`session_id`, `draft_hash`, `config_digest` equal to the
experiment plan's current `trust_digest`, `confirm: true`). Missing
confirmation returns `confirmation_required`; a changed plan digest returns
`configuration_changed`; changed/tampered/expired/cleared steps return
`draft_changed`, `draft_not_found`, `authorization_expired` or
`session_closed` before any step runs. Authorization is re-checked at
validation and again immediately before execution admission. A timeout stops at
the failed step and never executes later steps. Prove the old version fails,
the fixed version passes and a reverted version fails with the original
failure shape; keep a normal-width or normal-input control passing on all
three versions. Destroy the experiments and report cleanup.

## Version and failure routing

- **New skill with an older server or plugin:** report the missing
  capability (for example no `debug_breakpoint`, no `variables` scope or old
  capture artifact), then use static probes, bounded `debug_trace` or an
  existing authorized workflow. Do not fabricate call attribution, line
  numbers, variable values or event numbers.
- **New server with an older plugin:** report `plugin_missing` or
  `plugin_incompatible`; capture protocol 2 is refused before reservation
  because it cannot guarantee redacted error/frame evidence. Do not inject
  Lua hooks through `exec_lua` to substitute for the plugin.
- **No permission or evicted evidence:** state exactly what is missing, ask
  for the smallest new capture/breakpoint scope or reproduction, and stop.
  Never automatically upgrade scopes or request secrets.
- **LSP diagnosis:** if `debug_inspect_lsp`, diagnostics or an existing LSP
  probe already answer the question, do not start a runtime breakpoint or
  snapshot just to inspect variables. Request variables only when the
  question requires their runtime value.
- **Configuration changes:** runtime values are read-only evidence. Apply a
  candidate configuration fix only on a copy or in a sandbox, never in the
  user's live configuration; report the diff and verification evidence.
- **Performance:** stop capture and breakpoint hooks before measuring a
  baseline, and report any remaining hook owner, JIT flush cost, `hook_conflict`
  or `isolation_not_guaranteed`.
