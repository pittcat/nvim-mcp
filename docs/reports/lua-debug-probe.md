# U2 Lua and DAP Feasibility Report

## Environment and pinned inputs

| Item | Value |
| --- | --- |
| OS / arch | macOS 24.6.0 arm64 (darwin) |
| Neovim | `NVIM v0.13.0`, Release |
| Lua runtime | `Lua 5.1` / `LuaJIT 2.1.1795877850` |
| Rust | `cargo 1.100.1 (3acc79c0f 2026-11-05)` |
| OSV | `jbyuki/one-small-step-for-vimkind` commit `1af6ffb9b5229a856e8090fa2f680e0931a5aace`, vendored under `src/testdata/debug/osv` with its MIT license (no network needed at test time) |
| Fixture | `src/testdata/debug/runtime/probe.lua` (markers `probe-hit:*` map expected lines) |
| Test entry | `cargo test --test debug_probe -- --test-threads=1 --nocapture` (4 passed, 0 failed) |
| Raw captured output | Tmp log from the run; values transcribed below |

All targets were disposable `nvim --headless --clean -u NONE` processes. No
developer instance was connected. P03–P05 used a real TCP DAP client and two
independent stdio MCP sessions for out-of-band verification; the client-side
watchdog in P05 drops the debug channel after a 250 ms deadline.

## Support matrix

| Scenario | Result | Evidence summary |
| --- | --- | --- |
| P01 sync / delayed / scheduled / coroutine / tail | PASS (supported with documented limits) | Sync: result `width=7`, marker line 31 hit, locals `width=7`, frame `sync_function`/`Lua`. Delayed: `@probe-delayed.lua` loaded after hook install, result `3`, loop-body lines include 4. Scheduled: `vim.schedule` callback ran (`done=true`), marker line 39 hit. Coroutine: main-thread hook inherited (1 hit) and explicit per-thread `debug.sethook(co, ...)` also hit (1); value `7`. Tail call: target line 44 hit, local `depth=1`, result `2`; frames show missing caller levels and the line frame reports `name=tail_caller` with target `linedefined=43`, so callers must not be inferred from the line-frame name. |
| P02 external hook preservation | PASS | Pre-existing hook with mask `l`, count `2` returned conflict (`installed=false`), original function/mask/count preserved, collector hits `0`, external callback ran (`34` calls after), function result unchanged. Own hook remove restored `nil` and `0` hits after removal. When another tool replaced our hook, removal reported `hook_replaced`/`removed=false` and left the replacement hook, mask `l`, count `2`, callback active (`37` calls). |
| P03 OSV attach, breakpoint, stack, scopes, variables, steps, continue, disconnect | PASS | Attach/initialize negotiated supportsConfigurationDone; breakpoint verified and stopped at fixture line 72 in `osv_workflow`; stack source resolved to fixture; `Locals` variable `width=3`; `next` -> line 73; `stepIn` -> leaf line 67; `stepOut` -> line 74; `continue` -> trigger result `done:6`; graceful `disconnect` success and target hook reported `none` afterwards. |
| P04 paused parallel probes | PASS (observed timings) | While stopped at the breakpoint, three independent channels answered concurrently: DAP `threads` succeeded in `397 µs`; normal RPC from a second MCP session returned `2` in `410 µs`; an independent edit session wrote and read `PAUSED-EDIT` in `758 µs`. Each probe used its own connection/client; none used the DAP channel to prove editor recovery. |
| P05 disruption recovery | PASS | Three fresh targets each recovered within 5 s and remained editable: abrupt client socket drop (`755 µs`), graceful DAP disconnect (`952 µs`), watchdog timeout drop (`915 µs`). Target PID alive in all cases and the pending trigger completed with `done:6`. OSV was stopped explicitly afterwards; killing a target was never used as recovery evidence. |
| P06 hook off/on raw samples | PASS (measured) | Same workload `M.workload(20000)`, 2 warmup pairs, 5 raw samples per group, mask `l`, alternating hook-state ordering; raw values in table below. `jit.flush()` supported. With a hot JIT trace, line hooks observed only `9` events (loop body lines missed); after `jit.flush()` at hook installation, `40009` line events covered the loop. |

## P06 raw samples (milliseconds, wall / CPU, hook events)

| Sample | off wall / cpu | on_hot wall / cpu / events | on_flush wall / cpu / events |
| ---: | --- | --- | --- |
| 1 | 0.1404 / 0.141 | 0.0310 / 0.031 / 9 | 1.9875 / 1.988 / 40009 |
| 2 | 0.1414 / 0.141 | 0.0310 / 0.031 / 9 | 1.9958 / 1.996 / 40009 |
| 3 | 0.1586 / 0.159 | 0.0310 / 0.031 / 9 | 2.0138 / 2.014 / 40009 |
| 4 | 0.0437 / 0.044 | 0.0315 / 0.031 / 9 | 1.9998 / 1.999 / 40009 |
| 5 | 0.0420 / 0.043 | 0.0330 / 0.032 / 9 | 1.9877 / 1.988 / 40009 |
| Median | 0.1404 / 0.141 | 0.0310 / 0.031 / 9 | 1.9958 / 1.996 / 40009 |

The first three `off` samples and the two later ones differ because the
workload's JIT trace was still being reached during the run; raw samples are
kept instead of discarding them. `on_hot` is fast precisely because the line
hook is bypassed inside the compiled trace; `on_flush` is the honest
full-coverage cost for interpreted/freshly flushed functions.

## Key conclusions for P0/P1 design

1. **Line coverage needs a JIT decision.** LuaJIT compiled traces skip line
   hook events (`9` events vs `40009` expected loop-body events). A production
   hook that must see hot lines (call tracing and breakpoints) has to flush
   JIT traces when installing the hook (`jit.flush()` is available here), or
   explicitly report reduced coverage. Flushing increases measured line-hook
   cost by roughly 14× on this small workload.
2. **Line events can repeat per source line.** Lines containing multiple
   bytecode operations (for example string concatenation) fired twice in a
   single call; two calls on such a line produced four line events. Breakpoint
   hit counting and call/return pairing must not treat repeated line events as
   repeated function calls, and a breakpoint on a multi-op line needs
   deduplication on resume (observed with OSV at fixture line 72 before
   moving the marker to a single-operation line).
3. **Hook ownership is testable and safe.** Pre-existing hooks expose their
   function, mask and count through `debug.gethook()`; refusing to replace them
   preserves all three and their callback. Checking the current hook against our
   own sentinel before clearing prevents removal of another tool's hook.
4. **Coroutines and tail calls have known shapes.** This LuaJIT/Neovim build
   inherits the main-thread hook into a new coroutine and also accepts an
   explicit per-thread hook; call depth must still be tracked per thread.
   Tail-called frames lose the caller entry and report the call-site name on
   the surviving line frame, so missing callers must remain missing.
5. **OSV is usable only as P2 pre-research.** With the vendored commit, attach,
   breakpoint, stack, scopes, variables, all three steps, continue, disconnect
   and recovery from abrupt client loss/graceful disconnect/watchdog drop all
   worked. Paired RPC/edit probes stayed responsive while stopped. Because
   OSV is an external adapter with known line-hook/JIT caveats, P1 keeps the
   built-in non-blocking hook and exposes no production pause endpoint; the
   negative/positive probe results stay in this report for P2.
