# nvim-rs 0.10.0 Upgrade - Verification Record

Plan: `docs/plans/2026-12-17-1724-refactor-upgrade-nvim-rs-plan.md`

Date: 2026-12-17

## Environment

| Item | Value |
| --- | --- |
| Neovim | v0.13.0-dev-ac8459a (LuaJIT 2.1.1774896198) |
| Rust (project toolchain) | rustc 1.99.0, cargo 1.99.0 |
| Rust (MSRV check) | rustc 1.88.0, cargo 1.88.0 (installed via rustup for this check) |
| OS | Linux x86-64 |

Not available in this environment: `nix`, `pre-commit`, `stylua`,
`markdownlint-cli2`. The Nix shell commands were replaced by the equivalent
direct `cargo` commands below; pre-commit's formatting/lint/check hooks were
run individually (`cargo fmt --check`, `cargo clippy --all-targets
--all-features -- -D warnings`, `cargo build --locked`, `git diff --check`).
The Lua/Markdown hooks were not run because no Lua or Markdown files changed.

## Commands and results

| Check | Command | Result |
| --- | --- | --- |
| Locked build | `cargo build --locked` | passes |
| Rust 1.88.0 locked build | `cargo +1.88.0 build --locked` | passes |
| Dependency resolution | `cargo tree --locked -i nvim-rs` and `grep -c '^name = "nvim-rs"' Cargo.lock` | single `nvim-rs v0.10.0` |
| Full test suite | `NO_PROXY=127.0.0.1,localhost no_proxy=127.0.0.1,localhost ./scripts/run-test.sh -- --show-output --test-threads=4` | 526 passed, 0 failed, 9 ignored across 21 suites |
| Formatting | `cargo fmt --check` | clean |
| Clippy | `cargo clippy --all-targets --all-features -- -D warnings` | no warnings |
| Whitespace/conflicts | `git diff --check` | clean |

Notes on the full test run:

- The first full run used the default test thread count and every suite passed
  except `tests/ui_stress.rs::t095_pty_cycles_create_observe_capture_destroy_without_residue`,
  which counts private runtime directories under `/tmp` while other tests in
  the same binary create them concurrently (`before 3, after 4`). Running that
  test alone passes (`cargo test --test ui_stress t095_pty_cycles_create_observe_capture_destroy_without_residue`),
  and the complete suite passes with `--test-threads=4` as recorded above.
  This is a pre-existing test concurrency sensitivity, not a client failure.
- Local HTTP tests require bypassing the configured HTTP proxy, hence the
  `NO_PROXY` environment variables.

## Dependency changes

`Cargo.toml`: `nvim-rs` 0.9.2 -> 0.10.0 with `use_tokio` retained.

| Crate | Before | After | Why |
| --- | --- | --- | --- |
| `nvim-rs` | 0.9.2 | 0.10.0 | Target upgrade (R1) |
| `rmp` | 0.8.14 | 0.8.15 | nvim-rs 0.10.0 requires `rmp >= 0.8.15` |
| `tokio` | 1.49.0 | 1.54.2 | nvim-rs 0.10.0 requires `tokio >= 1.52.3`; direct range `1.49` already permits it |
| `tokio-util` | 0.7.16 | 0.7.20 | nvim-rs 0.10.0 requires `tokio-util >= 0.7.18` |
| `tokio-macros` | 2.6.0 | 2.7.2 | follows `tokio 1.54.2`; adds `syn 3.0.10` |
| `libc` | 0.2.178 | 0.2.191 | follows `tokio 1.54.2` / `tokio-util 0.7.20` |
| `mio` | 1.0.4 | 1.2.6 | follows `tokio 1.54.2` |
| `socket2` | 0.6.0 | 0.6.7 | follows `tokio 1.54.2` |
| `windows-sys` (0.59.0) | present | removed | no remaining dependent after `tokio`/`mio`/`socket2` update |
| `byteorder`, `bytes 0.4.12`, `futures 0.1.31`, `iovec`, `tokio-io` | present | removed | old `futures 0.3` `io-compat` feature path enabled by nvim-rs 0.9.2; removed by nvim-rs 0.10.0 |
| `paste` | 1.0.15 | removed | old `rmp 0.8.14` dependency; `rmp 0.8.15` no longer uses it |

No unrelated direct dependency ranges were changed. The two timing-sensitive
test additions (`nvim-rs` 0.10.0 late-response behavior and reverse RPC) use
synchronisation events from the target instead of fixed sleeps.

## U1 baseline (nvim-rs 0.9.2) and post-upgrade results

U1 tests were added and run before changing `Cargo.toml`/`Cargo.lock`:

| Scenario | Test | 0.9.2 baseline | 0.10.0 |
| --- | --- | --- | --- |
| Concurrent requests each receive their own answer | `test_concurrent_requests_each_receive_their_own_result` | pass | pass |
| Pending calls end on peer close; another connection survives | `test_pending_requests_end_when_peer_closes_and_other_connection_survives` | pass | pass |
| Two partial batches + flush keep final characters/order | `grid::tests::t003b_two_partial_batches_then_flush_publish_final_characters_in_order` | pass | pass |
| Redraw consumer publishes only after flush, in order | `stream::tests::t011b_redraw_consumer_publishes_partial_batches_only_after_flush_in_order` | pass | pass |
| Existing bounded timeout does not leak late answer | `test_bounded_lua_timeout_does_not_leak_into_next_call` | pass | pass |
| Timed-out side-effect call runs at most once and connection survives | `test_timed_out_side_effect_call_runs_at_most_once` | **fail (pre-existing bug)** | pass |

Recorded 0.9.2 baseline failure: after the 50 ms timeout, the late response
arrived at the old io loop with a dropped receiver and the loop terminated with
`Ok(Err(InternalSendResponseError(2, Ok(Integer(PosInt(1))))))`; the completion
event never arrived and the connection was unusable. nvim-rs 0.10.0 discards
late responses without disconnecting other callers, so the same test now
passes and reports the remote counter as exactly `1` (no replay).

## U2 adapter verification

Only `NeovimHandler<T>` lost the `#[async_trait]` attribute on its upstream
`Handler` implementation; native async methods satisfy the new `impl Future`
return type. Project `NeovimClientTrait` keeps `async_trait` for dynamic
dispatch. No signature or behavior change was required in
`src/neovim/connection.rs` or `src/neovim/error.rs`.

| Check | Evidence |
| --- | --- |
| Invalid Lua -> `api_error`; closed channel -> `connection_lost`; bounded call -> `timeout` | `test_lua_execution`, `test_disconnected_channel_reports_connection_lost_and_reconnect_is_fresh`, `test_timed_out_side_effect_call_runs_at_most_once` |
| Reconnect after loop close starts fresh and receives no stale state | `test_disconnected_channel_reports_connection_lost_and_reconnect_is_fresh` |
| Reverse RPC: `ping` -> `pong`, unknown -> Nil | `test_reverse_rpc_ping_returns_pong_and_unknown_returns_nil` |
| U1 rerun after upgrade | all six scenarios pass |

## U3 shipped MCP surface verification

| Check | Evidence |
| --- | --- |
| Socket and TCP connect, read known buffer, disconnect, reconnect | `test_mcp_socket_and_tcp_read_disconnect_reconnect` |
| Failed target never routes to another target | `test_failed_target_never_routes_to_another_target` |
| UI attach, local partial redraw, flush, detach; subscription ends with no residual consumer | `test_u3_ui_attach_partial_redraw_flush_and_detach_cleanup`, `t011c_stop_consumer_ends_redraw_subscription_without_residual_consumer` |
| Dynamic Lua tool discovery, schema injection and execution | `test_dynamic_lua_tool_registers_lists_and_executes` |
| Error classification and resources | `test_mcp_error_classification_and_connections_resource` |
| Pre/post surface equality | temporary probe against baseline `nvim-rs 0.9.2` binary and upgraded `nvim-rs 0.10.0` binary; after normalising connection IDs and socket paths: 0 diff lines. 13 tools before connect, 39 after connect, same resources (`nvim-connections://`, `nvim-instances://`, `nvim-tools://`), same error types (`api_error`, `timeout`, `invalid_buffer`, `unknown_connection`) |

Skills assessment: no Skill changes. Skills do not depend on the Rust crate
directly, and the externally observable CLI, MCP tools, input schemas,
resources and error classifications are unchanged; the shipped Skill bundle
needs no update or repackaging.

## Definition of Done

- U1 has comparable before/after records; the pre-existing 0.9.2 failure is
  documented and resolved by the upgrade.
- U2 builds with both the project toolchain and Rust 1.88.0 under `--locked`;
  the lockfile contains a single `nvim-rs 0.10.0`; U1 has no new failures.
- U3 proves external behavior compatibility through real Neovim integration
  tests and a normalized before/after MCP surface comparison.
- Temporary probe files and baseline build artifacts were created only outside
  the repository (`/tmp`) and are not part of the change set.
