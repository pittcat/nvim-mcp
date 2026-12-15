# Neovim Configuration and Plugin Diagnostics - Verification Record

Plan: `docs/plans/2026-12-14-2306-feat-neovim-plugin-diagnostics-plan.md`

Date: 2026-12-15

## Environment

| Item | Value |
| --- | --- |
| Neovim | v0.13.0 (LuaJIT 2.1.1795877850) |
| Rust | rustc 1.99.1, cargo 1.99.1 |
| StyLua | 2.4.0 |
| lazy.nvim sample | local fixture `sample-1` in `src/testdata/debug/plugins/lazy-sample`, not upstream lazy.nvim |
| LuaJIT sampler | available (`jit.profile`, reported per run in `debug_profile`) |
| Test configurations | local copies under `src/testdata/debug/` only |

Not available in this environment: `nix`, `pre-commit`, `markdownlint-cli2`.
Their checks were replaced by the direct commands listed below; the Markdown
lint was not run.

## Commands and results

| Check | Command | Result |
| --- | --- | --- |
| Build | `cargo build --bin nvim-mcp` | passes |
| Full test suite | `cargo test -- --test-threads=4` | 125 passed, 0 failed |
| Clippy | `cargo clippy --all-targets --all-features -- -D warnings` | no warnings |
| Rustfmt | `cargo fmt --all -- --check` | clean for every file this change touches; `src/logging.rs`, `src/main.rs` and `src/server/resources.rs` differ under the local rustfmt and were left as committed |
| StyLua | `stylua --check src/server/lua/debug/ src/testdata/debug/ lua/nvim-mcp/init.lua` | clean |
| Documentation coverage | `server::tools::tests::test_every_static_tool_is_documented` | every built-in tool is named in `docs/tools.md` |

The integration tests start the compiled `nvim-mcp` binary, so the binary must
be built before `cargo test` (as `scripts/run-test.sh` does).

## Unit results

| Unit | Input | Expected | Actual |
| --- | --- | --- | --- |
| U1 | Nested table through `exec_lua` with and without `format: json`; argument with quotes and newlines; blocking call with `timeout_ms` | Old format unchanged; JSON equal to the table; argument verbatim; timeout reported and not retried; late answer not delivered to the next call | as expected (`test_exec_lua_keeps_debug_format_and_adds_json`, `test_execute_lua_with_args_*`, `test_bounded_lua_timeout_does_not_leak_into_next_call`) |
| U2 | Two instances of the same project; empty history; long Chinese multi-line message | Different PIDs; empty page; paginated lines without mojibake; dynamic tool named `debug_trace` refused, `trace` accepted | as expected |
| U3 | Buffer-local `gd` over a global mapping in a Go buffer without a client; two windows with different `number`; two `BufWritePre` callbacks; global and buffer-local command | Both facts reported with the global definition kept; per-window values; conflicting target refused; both callbacks listed with unknown line where absent; no command run | as expected |
| U4 | Two runtimepath entries with the same module; cached module without a file; lazy.nvim sample with loaded, not loaded, not installed and cyclic plugins; no manager | Candidates only when evidence is missing; statuses `loaded`, `not_loaded`, `not_installed`, `unknown`; nothing loaded by the query | as expected |
| U5 | Two HTTP sessions on one shared connection; reconnect to the same address | Session B cannot read or delete session A's snapshot or trace; session A keeps its records; trace handle refused after reconnect | as expected |
| U6 | One save with two registered callbacks; capacity 2 with three events; two parallel traces; expiry | One `BufWritePre` event recorded, registration count not used; oldest event dropped and visible in the cursor; stopping one trace keeps the other and the user group; expired trace leaves no listener | as expected |
| U7 | Same configuration in two processes; added mapping, removed callback, changed option; disconnect; unnamed buffer | Empty diff for internal ID changes; only the real changes reported; diff still works after disconnect; unnamed buffers listed as uncomparable | as expected |
| U8 | `clean`, `minimal`, `user_config`, `custom`; failing and hanging configuration; cancellation; escaping symlink | Private XDG and working directories; no experiment in `get_targets`; failure, hang and cancellation leave no process or directory; symlink refused; working file unchanged | as expected |
| U9 | Duplicated registration before and after a fix; wait that never succeeds; health for an existing and a missing component | Verdict `fail` then `pass`; later steps not executed after a failed assertion or a timeout; `checked` versus `component_missing` | as expected |
| U10 | Buffer without a client; in-process client without `definition`; missing parser; Lua buffer | Different basis for "no client" and "client lacks the capability"; parser reported missing; node and captures reported when the parser exists | as expected |
| U11 | Chinese text with byte columns; extmark layers; link chain; link cycle; changed link; out-of-range position | Byte columns; layers with namespace and priority; link followed; cycle bounded; only the changed definition differs; out-of-range refused | as expected |
| U12 | Two slow callbacks and one failing callback; cold and warm start; cancellation; existing hook | Each callback recorded once per run; error rethrown unchanged; cold and warm samples with median and unit; cancellation reaps the process; conflict reported and instrumentation skipped | as expected |
| U13 | A and B fail together, each alone passes; budget 6; cancellation; plugin directory that does not exist | Candidates `plugin_a`, `plugin_b` with single results and removal verification; `budget_exhausted` with tested sets; `cancelled`; `baseline_invalid` | as expected |

## Troubleshooting paths without caller-written Lua

1. Key mapping does nothing: `debug_get_environment`, `debug_inspect_keymap`,
   `debug_inspect_lsp` (covered by
   `test_debug_inspect_keymap_reports_buffer_local_override`).
2. A save runs something twice: `debug_inspect_autocmd`, `debug_trace`,
   `debug_profile` in an experiment (covered by
   `test_debug_trace_records_observed_events_only` and
   `test_debug_profile_measures_startup_callbacks_and_lua`).
3. Two plugins only fail together: `debug_inspect_plugin`, `debug_sandbox`,
   `debug_bisect_plugins` (covered by
   `test_debug_bisect_finds_pairwise_conflict`).

## Observed limits

- `nvim_get_option_info2` reports no line for values set through `vim.opt`;
  the origin then shows the script and line 0, and `known` reflects whether
  the script was resolved.
- `get_captures_at_pos` returns nothing in an instance started with `-u NONE`
  and without the treesitter highlighter; the probes iterate the highlights
  query themselves.
- `:checkhealth` runs asynchronously; the probe waits for the report buffer
  to become read-only (at most 10 seconds).
- With a busy start-up configuration the RPC socket may already accept
  connections while the entry file is still running; the handshake call then
  times out after 5 seconds and the instance is cleaned up.
