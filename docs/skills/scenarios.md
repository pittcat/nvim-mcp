# Skill scenarios and evidence

Last updated: 2026-12-19.

This file records how each bundled skill and the install path were checked.
Status labels:

- **verified**: an automated command in this repository passed.
- **recorded**: a manual run with the stated environment.
- **unverified**: not executed. The reason and the missing environment are
  given. An unexecuted check is never marked as passed.

## Automated evidence

| Check | Command | Result |
| --- | --- | --- |
| Lua rules, templates, CLI and contract | `python3 tests/skills_lua.py` | verified: 11 checks passed |
| Manifest and list | `cargo test --test skills_catalog` | verified: 3 passed |
| Help, dispatch and exit codes | `cargo test --test skills_cli` | verified: 12 passed |
| Install, preview and conflicts | `cargo test --test skills_install` | verified: 8 passed |
| Instance discovery, selection and CLI | `cargo test --test instances_cli` | verified: 14 passed |
| Private manifest unit tests | `cargo test --bin nvim-mcp skills::` | verified: 23 passed (nine-entry catalog) |
| Package and offline install | `scripts/check-skills-package.sh` | verified: nine catalog entries; the Cargo binary passed list/install checks with proxy variables pointed at a closed port and `CARGO_NET_OFFLINE=true`; the Nix binary was skipped |
| Full regression suite | `./scripts/run-test.sh --no-fail-fast -- --show-output` with `NO_PROXY`/`no_proxy` set to `127.0.0.1,localhost` | verified: 301 passed, 0 failed (241 lib, 23 binary, 14 instances, 3 catalog, 12 CLI, 8 install) |

The full suite was first run with the environment's `HTTP_PROXY` pointing at an
internal proxy; eight existing HTTP integration tests then failed because that
proxy redirected `127.0.0.1` traffic. Re-running with `NO_PROXY` and `no_proxy`
covering `127.0.0.1,localhost` made all tests pass, so the earlier failures are
an environment artifact, not a regression.

The install tests cover spaces and Chinese characters in the target path,
relative and absolute directories, duplicate names, byte-for-byte file
comparison, missing files, conflicts, `--force`, `--force --dry-run`,
reinstall skips, a directory that is a file, path-like names and symlinked
subpaths. The unit tests add an injected mid-write failure that keeps the
completed files and leaves no temporary file.

## Live MCP session evidence

Recorded 2026-12-15 with `target/debug/nvim-mcp --connect auto` over MCP stdio
(newline-delimited JSON-RPC, protocol `2024-11-05`). The target was Neovim
`0.13.0-dev+ac8459a`, started as two detached headless instances with
`-u NONE --headless --listen` on sockets named
`/tmp/nvim-mcp.%tmp%nvim-mcp-live%project.<pid>.sock` for a temporary git
project. Both instances had `shared.txt` open; instance B had an unsaved first
line `UNSAVED-MARKER-乙`. The project also contained `big.txt` with 2000
Chinese lines. Proxy variables were unset. The processes, sockets and fixtures
were removed after the run.

| Plan item | Observed evidence |
| --- | --- |
| U2.1 / AE3 | `get_targets` returned both sockets. `debug_get_environment` showed the same cwd, distinct PIDs `1136371`/`1136372`, and `modified` false/true. Reading buffer 1 through B returned `UNSAVED-MARKER-乙`; through A it returned `第一行中文`. Only the selected instance exposed its marker. |
| U2.2 | After B was killed, `list_buffers` returned `error_type: stale_connection` with `suggested_action: reconnect`. `get_targets` then listed only A and removed the dead socket; reconnecting B returned `connection_lost`. A kept working. Automatic replay of a timed-out `exec_lua` was not executed. |
| U2.3 | `navigate` opened `big.txt` at zero-based line 1999. `read` with `buffer_id` and `start=0,end=2` returned `行号-0001/0002`; `start=1998,end=2000` returned `行号-1999/2000`. The cursor stayed at row 1999 before and after both reads. |
| U2.4 | `resources/list` advertised `nvim-connections://` and `nvim-tools://`. `cursor_position`, `list_buffers` and `read` completed the read-only query without reading any resource. The server always exposes resources here, so the resource-unavailable branch itself was not reproduced. |
| U3.1 | A global and a buffer-local `gX` mapping and buffer-local `shiftwidth=7` were set. `debug_inspect_keymap` returned both definitions and an `effective` entry with `scope: buffer:/tmp/.../shared.txt`, `window: 1000`, `source: observed`. `debug_inspect_option` returned `value: 7`, `scope: buf`, `source: observed`. |
| U3.2 | `debug_inspect_lsp` on a buffer without a client returned `attached: []`, `clients: []`, `definition.available: false` and the basis "no language server client is attached to this buffer". The command-missing and capability-absent branches were not exercised. |
| U3.3 | `debug_inspect_plugin` for a missing name returned an empty plugin list with warnings that no plugin manager table was found, load state is unknown, and the name is absent. `debug_inspect_runtime` for a missing module returned `loaded: false`, no candidates and the runtimepath. |
| U3.4 | `debug_trace` start returned a trace ID and `state: active`; get returned the retained page; stop returned `state: stopped`, `retained: true`; a later get returned the frozen page; clear returned `cleared: true`. No observer remained. |
| U4.1 | `debug_reproduce_issue` with `1 + 1 == 3` returned `completed: false`, `failed_index: 0` and "expected three: eq did not hold: actual 2, expected 3". Repeating the step with the expected value changed to 2 returned `completed: true`. This proves the assertion mechanism can fail and pass and that the live instance kept its PID and buffer state; it does not prove a plugin fix, because the input and expected value changed between runs. |
| U4.2 | The custom plan reported `executes_user_code: true` and a `trust_digest`. `create` without `confirm_trusted` returned `confirmation_required` and left the experiment list empty; with confirmation it became ready. `destroy` returned `directory_removed: true`, `process_reaped: true` and an empty list. A forced timeout was not induced. |
| U4.3 | `debug_profile` with two samples reported cold median `4.048 ms` and warm median `9.151 ms`, a `User`/`LiveCheck` callback count of 2 with mean `0.043 ms`, and Lua heap before/after per run. The LuaJIT sampler was unavailable, which the result listed under `not_covered`. |
| U4.4 | A bisect with an always-false assertion ran four trials (the requested budget was raised to four) and ended `status: done` with `reason: empty_set_does_not_pass`, `status: inconclusive` and `candidates: null`; no single plugin was named. `debug_bisect_start` returns the `bisect_id` that `debug_bisect_status` and `debug_bisect_cancel` require; cancellation only acknowledges the request and must be polled to a terminal state. Cancellation and an explicit budget-exhaustion reason were not exercised. |

## Entry routing

Each entry must trigger on its own intent and must not take over a
neighboring intent.

| Entry | Triggers for | Neighboring intent that stays elsewhere |
| --- | --- | --- |
| `nvim-mcp` | connect, attach, recover stale or empty connection | reading buffer text (`nvim-context`) |
| `nvim-context` | cursor, selection, unsaved content | broken key or option (`nvim-debug`) |
| `nvim-debug` | keys, options, commands, events, plugins, highlights | LSP attachment (`nvim-lsp-debug`) |
| `nvim-lsp-debug` | LSP attachment, jump, diagnostics, formatter | plugin fix verification (`nvim-plugin-dev`) |
| `nvim-plugin-dev` | load a plugin under development, verify a fix | timing or conflict (`nvim-performance`) |
| `nvim-config-fix` | diagnose and verify a configuration fix on a copy | plugin source changes (`nvim-plugin-dev`) |
| `nvim-performance` | startup, callback and Lua cost, plugin conflicts | connection setup (`nvim-mcp`) |
| `generate-safe-nvim-lua` | generate constrained Lua for `exec_lua` | repairing existing Lua (`rewrite-unsafe-nvim-lua`) |
| `rewrite-unsafe-nvim-lua` | repair existing unsafe or deprecated Lua | fresh generation (`generate-safe-nvim-lua`) |

The two Lua entries were added to this repository by the maintainer in commit
`8624d92` (`pittcat <pitt_wenchao@outlook.com>`) and are distributed under the
repository `LICENSE` (Apache-2.0). `Cargo.toml` still declares
`license = "MIT"`; that metadata disagrees with the `LICENSE` file and must be
reconciled before publishing the crate. The JSON contracts were retained; the
preflight scripts gained a stdin/path CLI and literal-encoding helpers, and
`templates.json` now quotes interpolated text and highlight groups. The Python
preflight needs Python 3; when it cannot run, the skill must not claim
`lint_passed: true`. No machine-specific paths, caches or design notes are
included.

## Plan scenario records

### U1: Lua skills keep their contract

1. Current buffer name as input maps to `get_current_file`; the generated
   payload passes the documented JSON contract and the rule check.
   **verified** structurally by `tests/skills_lua.py` (`contract_examples`,
   `templates_lint_clean`). These checks hard-code expected JSON and do not
   prove what an agent produces at runtime; that remains **unverified**.
2. A deprecated virtual-text call and a command execution are detected; the
   rewrite policy returns `need_probe` or `rejected` with an empty `code` for
   rejections. **verified** by `forbidden_patterns_blocked` and
   `contract_examples`.
3. Missing capability information leads to the probe template, and missing
   Python must not be reported as a passing check. The text rule, the clean
   probe template, the stdin/path preflight CLI and unfilled-placeholder
   blocking are **verified** by `tests/skills_lua.py`; the agent's runtime
   choice is not machine-checkable here and stays **unverified** for agent
   behavior.

### U2: connection and context

1. Covers AE3. Two instances, one with unsaved content: the evidence fields
   to compare are PID, working directory, buffer name and modified state.
   **verified** live: both targets were listed, the environments differed only
   in PID and `modified`, and only instance B returned its unsaved marker.
   `debug_get_environment` returns a sanitized `config.launch` summary
   (`clean`, `listen`, `startup_commands`) and no `argv`; **verified** by
   `test_debug_get_environment_identifies_two_instances`.
2. A stale connection must be rediscovered and re-verified, and a timed-out
   `exec_lua` must not be replayed. Stale detection, socket removal and
   `connection_lost` on reconnect were **verified** live. Automatic replay of
   a timed-out `exec_lua` was **unverified** because no timeout was induced.
3. Chinese first and last lines and a large file read by buffer ID with a
   zero-based half-open range. **verified** live on a 2000-line file; the
   cursor did not move.
4. Resource interface unavailable: fall back to `get_targets`, `connect` and
   `debug_get_environment`. The tools path completed the query without reading
   resources (**verified** live); the resource-unavailable branch itself is
   **unverified** because the server always advertises resources.

### U3: general and LSP diagnostics

1. A buffer-local mapping overrides a global one; the effective mapping and
   its source are reported. **verified** live: the effective entry named the
   buffer scope and window, and the option probe returned the buffer-local
   value.
2. A failed jump is classified as not attached, command missing or capability
   absent; no restart is attempted. The not-attached case was **verified**
   live; the command-missing and capability-absent branches are **unverified**.
3. Unknown or truncated plugin records lead to another page or an explicit
   evidence gap. **verified** live: a missing plugin and module produced
   explicit warnings and an empty, paged result instead of a guess.
4. A temporary trace is stopped or cleared and no observation task remains.
   **verified** live: start, get, stop, frozen read and clear all succeeded.

### U4: plugin verification and performance

1. A failing assertion and a passing assertion are reported without changing
   the working instance. **verified** live for the assertion mechanism: the
   step reported `actual 2, expected 3`, then passed after the expected value
   was changed to 2, and the live instance kept its PID and buffer state.
   **unverified** for a real fix: a before/after comparison must keep the
   input, environment, steps and expected values identical and replace only the
   plugin implementation; the recorded run changed the expected value, so it
   cannot prove a fix.
2. An untrusted configuration stops at the plan; a timeout reports the
   cleanup result. Trust gating and destroy cleanup were **verified** live
   (`confirmation_required`, then `directory_removed` and `process_reaped`).
   An induced timeout was **unverified**.
3. Cold and warm start-up medians are reported separately, with callback and
   Lua coverage. **verified** live: cold `4.048 ms`, warm `9.151 ms`, a timed
   `User`/`LiveCheck` callback and Lua heap before/after. The LuaJIT sampler
   was unavailable and reported under `not_covered`.
4. A bisect reports polling, cancellation, budget use and an undecided result
   without naming one plugin. The undecided result was **verified** live
   (`inconclusive`, `empty_set_does_not_pass`, no candidate). Status and
   cancellation require the `bisect_id` returned by start, and a cancel result
   only acknowledges the request, so the caller must keep polling that ID.
   Cancellation and an explicit budget-exhaustion reason were **unverified**.

### U5-U7: distribution, install and help

- Nine unique entries are listed outside the source tree; `shared` is not an
  entry. **verified** by `tests/skills_catalog.rs`.
- Missing dependencies, duplicate target paths and name mismatches fail the
  manifest unit tests. **verified** by `src/skills/catalog.rs` tests.
- No arguments, explicit connection, version and the management-command
  dispatch are parsed correctly. **verified** by the unit tests in
  `src/main.rs` and the `version` case in `tests/skills_cli.rs`. HTTP startup
  is covered by the server integration tests, not by `tests/skills_cli.rs`;
  the CLI file only checks that service arguments are rejected on management
  commands.
- Covers AE1. One conflicting file blocks the whole batch; `--force` replaces
  only the selected files and preserves extras. **verified** by
  `tests/skills_install.rs`.
- A preview writes nothing, including `--force --dry-run`, and timestamps stay
  unchanged. **verified** by `tests/skills_install.rs`.
- Top-level help, install help and `setup`/`setup --help` contain the
  examples and exit successfully. Extracted commands are split with a
  quote-aware tokenizer, and the install examples are executed in an isolated
  `HOME`/`XDG_CONFIG_HOME`; a sentinel client config is checked for unchanged
  content and mtime. **verified** by `tests/skills_cli.rs`.
- Covers AE2. The help explains the empty-connection path from registration
  to manual connect and a buffer read. **verified** as text coverage; the
  live client path is recorded under U8.
- Management commands (`list`, `setup`, `install`) do not create or modify
  client configuration, including when an explicit `--log-level` is present.
  **verified** by `tests/skills_cli.rs` with a pre-seeded config sentinel.

### U8: package and real clients

1. The published crate contains every skill file; the binary built from the
   crate with `--offline` lists and installs nine entries, runs the installed
   Lua rules and handles a conflict. **verified** by
   `scripts/check-skills-package.sh` for the Cargo binary: 15 required files
   were listed, the release build from the extracted crate succeeded with
   `--offline`, and the install checks ran with proxy variables pointed at a
   closed port and `CARGO_NET_OFFLINE=true`. The clean-directory install
   produced nine entries, the installed `tests/skills_lua.py` run passed 11
   checks, the reinstall reported `0 create`, and the forced reinstall
   restored a modified file. The same `check_binary` function runs for the Nix
   artifact, but `nix` is not installed here, so the Nix binary remains
   **unverified** and the script reports the skip separately. `flake.nix` uses
   `src = ./.;` without a file filter, so it includes `skills/` and `tests/`
   once they are tracked; they are tracked as of `8624d92`.
2. Covers F1 and AE2. A client registration plus a read-only query against
   one project. Both shipped registration examples were run against isolated
   client configs (`HOME` and `XDG_CONFIG_HOME` pointed at a temporary
   directory). Codex listed the server with `command: nvim-mcp`,
   `args: --connect auto`; Claude Code stored the same command and reported
   `Status: ✔ Connected` once the repository binary was on `PATH`, with no
   Neovim running. The clients were `codex-cli 0.177.4` and `Claude Code
   2.1.347`. This **records** registration and the empty-connection handshake
   only. The model-driven read-only query, its selected entry, tool trace,
   target PID, unsaved marker and cleanup result were not recorded, so they
   remain **unverified**.
3. Covers F2 and AE1. Updating a modified installation and reinstalling.
   **verified** by `tests/skills_install.rs`.
4. Covers F3 and AE3. One positive and one neighboring intent per entry, with
   multi-instance selection and experiment cleanup. Multi-instance selection
   and sandbox/trace cleanup were **verified** live through the underlying
   tools. The per-entry positive/neighboring routing was not exercised by a
   model, so that part remains **unverified**; the routing table above records
   the expected split.

### Multi-instance evidence

- Target parsing and dispatch (U1): `tests/instances_cli.rs` covers IPv4,
  bracketed IPv6, socket paths, refused connections, two PIDs under one
  project root, `a` versus `a.other`, project names containing dots and
  brackets, zero results, duplicate files, explicit cross-directory targets,
  identity conflicts, a target that exits after resolution, and the
  management-command help and argument conflicts. **verified** by
  `cargo test --test instances_cli` (14 passed).
- Selection refusal and generation binding (U7):
  `src/server/hybrid_router.rs` unit tests prove the reserved `connection_id`
  is stripped before strict-schema validation and that a replaced generation
  is refused between lookup and call. `src/neovim/integration_tests.rs` proves
  `navigate` and `read` reject a changed context with `context_changed`.
  **verified** by the lib/binary test targets.
- HTTP session isolation and recovery (U3, U6): the server integration tests
  cover two sessions on one process, a session-local manual binding, and
  recovery when the observed target changes. **verified** by
  `cargo test --bin nvim-mcp`.
- Skill/tool consistency: `src/server/tools.rs`
  (`skills_only_name_existing_tools_and_parameters`) scans every backticked
  identifier in the `SKILL.md` files and requires each to be a real tool name,
  a schema parameter or an allowlisted token; `changedtick` was added to that
  allowlist for the guarded `expected` parameter. **verified** by the binary
  test target.
- The two-editor, mixed plugin/native, model-driven end-to-end conversation
  (selection, refusal, before/after markers, post-exit listing) was not
  recorded as a live transcript in this environment. The tool-level behavior
  is machine-verified above; the model's routing choice remains
  **unverified**.

## Environment limits

- The repository checks were run with the system `cargo`/`rustc`, `python3`
  and `nvim`. `nix` and `pre-commit` were not available in this environment,
  so `nix build` and the pre-commit hook set are recorded as unverified.
  `markdownlint-cli2` 0.18.1 was run directly on the two new documents; with
  MD013 disabled it reported 0 errors. The default MD013 line-length rule
  flags long table rows, which the existing repository documents also exceed.
- The full suite needs the environment proxy to be neutralized here: the shell
  exports `HTTP_PROXY`/`HTTPS_PROXY` (and lowercase variants) pointing at an
  internal proxy, which breaks HTTP integration tests that target `127.0.0.1`.
- `codex` and `claude` executables exist. Their registration commands were run
  in isolated temporary configs, but no isolated account or model session was
  configured, so the model-driven read-only query was not run end to end.
  Codex has no health-check command; only the stored server entry was checked.
- Live MCP sessions were run with headless Neovim and an ad-hoc stdio client.
  The LuaJIT profiler was not available, so Lua sampling inside `debug_profile`
  is reported as not covered. Model-driven skill routing, an induced
  `exec_lua` timeout, bisect cancellation and a forced sandbox timeout were
  not exercised and stay unverified rather than being replaced by a text
  snapshot.

## Neovim and Agent collaboration plan verification (2026-12-16)

This round adds focus-preserving navigation, compact context snapshots,
Quickfix/review publication, opt-in review marks, opt-in external edit sync
and per-connection MCP resource subscriptions. Automated checks are joined by
real Claude Code and Codex conversations against two live Neovim instances,
with recorded tool traces, before/after state and tmux UI screenshots. See
`docs/reports/2026-12-16-nvim-agent-collaboration-acceptance.md` for the full
report and `docs/reports/assets/2026-12-16-nvim-agent-collaboration/` for the
sanitized evidence.

| Area | Evidence | Status |
| --- | --- | --- |
| U1 navigation | `cargo test --lib neovim::integration_tests::test_navigate` covers changedtick refusal, invalid line/multibyte column, unreadable target, terminal split, symbolic-link reuse, focus preservation, load callback drift and legacy compatibility | verified |
| U1 MCP plumbing | `cargo test --lib server::integration_tests::test_navigate_tool_show_mode_and_validation_errors` checks show mode, focus preservation and parameter errors | verified |
| U2 Quickfix | `cargo test --lib server::integration_tests::test_quickfix_tools_read_publish_and_validate_batches` covers empty lists, spaces/Chinese/tabs, pagination, list replacement, invalid batches leaving the list unchanged, virtual columns, text-only entries, location-list independence and closed windows; `test_quickfix_publish_keeps_source_and_focus_unchanged` proves no source or focus mutation | verified |
| U3 context | `cargo test --lib server::integration_tests::test_get_context_snapshot_selection_scope_and_limits` and `neovim::integration_tests::test_context_snapshot_is_single_call_live_and_versioned` cover live unsaved text, version reuse, char/line/block selection, stale marks refusal, scope nesting, missing parser, bounded UTF-8 truncation and `context_changed`; `python3 tests/skills_lua.py` verifies the active-selection snippet live | verified |
| U4 external sync | `cargo test --test surface_cli` covers Claude Edit/Write, Codex patch updates/add/move/delete, duplicates, unknown/failed/pre events, AE2 clean vs conflict behavior, ambiguous/missing instances, symlink/traversal/temp/directory guards, unauthorized sentinel address, timeout, option preservation, open focus behavior and failures; `neovim::integration_tests::test_surface_sync_refreshes_clean_and_preserves_conflicts` checks direct Lua sync | verified |
| U5 review marks | `neovim::integration_tests::test_review_marks_diff_attribution_shift_budget_and_cleanup` covers changed/added/deletion-to-empty marks, line shifts, duplicate sync, agent vs external attribution, save failure/success cleanup, review marks surviving save, batch clear and diff budget; `server::integration_tests::test_review_marks_tool_publish_jump_clear_and_no_source_writes` and `surface_cli::hook_marks_are_opt_in_verified_deduplicated_and_budgeted` cover opt-in, list/jump/clear and no file/buffer writes | verified |
| U6 subscriptions | `cargo test --test resource_subscriptions` covers stdio read/subscribe/unsubscribe/duplicate/idempotence, five resources, active Quickfix invalidation, burst coalescing, target cleanup after disconnect, HTTP two-session isolation, AE3 unsubscribe isolation and process replacement with no inherited events | verified (run with `NO_PROXY=127.0.0.1,localhost`) |
| U7 skills | `cargo test --test skills_catalog --test skills_install --test skills_cli` verifies nine entries, standalone self-contained installs outside the source tree, reference resolution, conflict preservation and offline help; `python3 tests/skills_lua.py` verifies Lua skills; shared safety defines old-server fallbacks | verified |
| Real clients F1-F3 | Claude Code 2.1.348 (`deepseek-v4.1-flash[1m]`) and Codex 0.177.4 (`gpt-6.3-astra`) ran natural-language F1/F2/F3 flows against live tmux-hosted Neovim instances; both preserved terminal focus, published review lists with marks after an explicit publish turn, and produced refreshed/conflict hook reports (Claude batch 3, Codex batch 4). Manual `nvim-mcp open` returned `shown` for a unique instance and `ambiguous_instance` with no state change for two same-project instances. UI screenshots and sanitized tool traces are recorded; clients exposed no subscription calls and used on-demand resource reads instead | verified |

The full suite passed with `NO_PROXY=127.0.0.1,localhost` and
`no_proxy=127.0.0.1,localhost` (299 lib, 23 binary, 14 instances CLI,
5 location-scope, 2 resource subscriptions, 6 server CLI, 5 skills catalog,
12 skills CLI, 10 skills install, 4 surface CLI; 380 passed, 0 failed).
`cargo clippy --all-targets --all-features -- -D warnings` passed.
`python3 tests/skills_lua.py` reported 12 checks passed. The environment
exports an HTTP proxy that otherwise intercepts loopback HTTP test traffic,
which is why the proxy-exclusion variables are required. The package script
passed for the Cargo artifact (offline list/install checks and 12 Lua checks);
Nix was not installed, so the Nix artifact is recorded as unverified.
`uvx pre-commit run --all-files` was run: yaml/toml checks, cargo fmt,
clippy and cargo check passed; trailing-whitespace, end-of-file-fixer, StyLua
and markdownlint-cli2 reported pre-existing failures in repository files
outside this change, including existing MD013 line-length findings. Their
unrelated auto-fixes were reverted. The new/changed Markdown documents were
checked separately with markdownlint-cli2 and MD013 disabled, matching the
existing documentation convention.


## UI automation and terminal verification scenarios (2026-12-16)

The 2026-12-16 Neovim UI/terminal plan defines scenarios E1-E8 and stress
checks S1-S8 in `docs/plans/2026-12-16-2021-feat-neovim-ui-terminal-plan.md`.
Automated coverage in this repository currently verifies:

| Scenario family | Evidence |
| --- | --- |
| Grid fidelity, spaces, wide/combining text, batched resize/cursor, split scroll, clear/shrink/grow, randomized updates, malformed payloads | `cargo test --lib neovim::ui::grid` (T001-T009) |
| Complete-frame stream, two flushes per notification, early/delayed first frame, cancellation, overflow resync | `cargo test --lib neovim::ui::stream` (T010-T014, T017 model coverage) |
| Persistent attachment, single UIEnter attachment, explicit 100x30 resize, Chinese float assertions and geometry, AE1 | `experiment_tests::test_t020_t021_t097...`, `test_t001_t044_t046_ae1...` |
| Image waits, next refresh, explicit baseline diff, reconstruction, frame errors | `cargo test --lib neovim::ui::history` (T025-T034), `test_t026_t027_t028_t030_t033_t097...` |
| Live authorization: observe-only denial, input, detach/revoke, reconnection invalidation, preservation of working instance | `experiment_tests::test_t035_t037_t038_t040_t042...` |
| Float visibility/z-order geometry helper | `observe.lua` `floats` probe, exercised by AE1 integration |
| Health summary aggregation, missing/deferred lazy, provenance/duplicates, truncation, request validation | `cargo test --lib server::debug::health`, `test_t099_t051_t052...` |
| Managed PTY model, DSR responses, resize, OSC neutrality, key conversion, write reports, renderer glyph/color/width/missing-font checks, PNG validation, artifact budgets/session isolation | `cargo test --lib server::debug::terminal`, `server::debug::artifacts`; `test_t058_t061_t062_t064_t068_t073_t074_t075...` |
| Release/tool docs and skills | `scripts/check-skills-package.sh`, `tests/ui_protocol.rs`, `tests/ui_stress.rs` |

Real-plugin/real-Agent acceptance (E1-E8), real Linux X11/Wayland/macOS desktop
window capture with a live Kitty display, and the long-running stress gates
(S1-S8) require dedicated desktop/Agent runners and are recorded as unverified
in `docs/reports/neovim-ui-terminal-verification.md`; simulated-model and
synthetic tests do not replace them.

## Plugin development regression plan: distribution (U6, 2026-12-17)

The `nvim-plugin-dev` skill now ships five references
(`connection-safety.md`, `exploration.md`, `ui-testing.md`, `mini-test.md`,
`regression.md`) and three templates (`minimal_init.lua`, `test_plugin.lua`,
`test_ui.lua`). Offline distribution evidence:

| Check | Command | Result |
| --- | --- | --- |
| C01 | `cargo test --test skills_catalog --test skills_cli --test skills_install` | verified: nine entries, unique nvim-plugin-dev entry |
| C02/C11 | same install tests, byte comparison with source/shared files | verified: full install contains all references/templates and shared safety bytes |
| C03/C04/C05/C06/C09/C10 | `tests/skills_install.rs` + `scripts/check-skills-package.sh` | verified: dry run writes nothing, reinstall skips, conflicts block the batch, force preserves extras, spaces/Chinese paths, fake `nvim` fails fast so install never starts an editor |
| C07/C08/C15 | `tests/skills_install.rs` | verified: symlinked template directory rejected, occupied reference path blocks without partial writes, instantiating a copied template leaves the installed template bytes unchanged |
| C12 | `installed_plugin_dev_references_resolve_without_the_source_tree` | verified: installed SKILL.md references resolve inside the installed skill |
| C13 | `scripts/check-skills-package.sh` | verified for the Cargo artifact: package list contains every skill file; release build from the crate with `--offline`; installed template/ref bytes match the repository; `python3 tests/skills_lua.py` 12 checks passed. Nix binary skipped (nix not installed) and recorded as unverified |
| C14 | `tests/skills_cli.rs::setup_prints_the_embedded_offline_guide` + `docs/skills/setup.md` | verified: setup guide states mini.test is an independent target-project dependency and documents the offline `NVIM_PLUGIN_DEPS` convention |

C07-C15 installation checks use the built binary with proxy variables pointed
at a closed port and `CARGO_NET_OFFLINE=true`; no network is used.

## Plugin development regression plan: end-to-end acceptance (2026-12-17)

The deterministic acceptance suite was run after U1-U7:

| Check | Command | Result |
| --- | --- | --- |
| Template/artifact checks (V/G/A + adversarial) | `python3 tests/plugin_dev_eval.py` | verified: 25/25 checks passed (picker smoke, G01-G25, template syntax/placeholder, skill guidance) |
| Deterministic E/oracle checks | `python3 tests/plugin_dev_oracle.py` | verified: 16/16 checks passed (installed-skill E2E, defect control/combined matrix, E01-E03, E04/E05 scorer calibration, E06-E15) |
| Full Rust regression suite | `NO_PROXY=127.0.0.1,localhost ./scripts/run-test.sh -- --show-output` | verified: 471 passed, 0 failed, 2 ignored (desktop-only ignored tests), including adversarial skip/ambiguity/source/run_id/verdict checks |
| Adversarial re-review | skip scope, ambiguous relative project_dir, tampered runner source, run_id traversal, Lua exit-code conflict, scorer metadata, unedited template | verified: fixes committed and all checks re-run green |
| Formatting and clippy | `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` | verified clean |
| Offline package and install | `./scripts/check-skills-package.sh` | verified for Cargo artifact; Nix binary skipped because `nix` is unavailable |
| Real Agent blind protocol (A01-A20, E04/E05) | isolated evaluation environment | **not run here**: requires a separate history-free container/session without the plan, scoring scripts or defect answers; the oracle verifies defect triggering and scorer calibration only |

Detailed evidence, defect table, metrics and limitations are in
`docs/reports/2026-12-17-plugin-dev-regression-acceptance.md`.

## Multi-backend UI automation verification (2026-12-17)

The 2026-12-17 plan adds the shared `references/ui-automation.md` reference to
`nvim-mcp`, `nvim-debug`, `nvim-plugin-dev` and `nvim-config-fix`, plus
multi-backend screen steps, regions/matching, structured results and sandbox
screen resources/subscriptions. See
`docs/reports/2026-12-17-multi-backend-ui-automation-verification.md` for the
full evidence table and blocked items.

| Area | Evidence | Status |
| --- | --- | --- |
| Skill catalog and install | `cargo test --test skills_catalog --test skills_cli --test skills_install` verifies nine entries, the shared reference in the four role skills, standalone single-skill installs, full byte-identical install, conflict preservation, preview and reinstall; `python3 tests/skills_lua.py` and `python3 tests/plugin_dev_eval.py` pass | verified |
| Installed example replay | `cargo test --test ui_scenarios installed_ui_automation_example_matches_schema_and_replays` installs `nvim-plugin-dev` offline, extracts the JSON example from `references/ui-automation.md`, validates it against the advertised tool schema and replays it | verified |
| Scenario matrix (Persistent + PTY) | `cargo test --test ui_scenarios scenario_matrix_persistent_and_pty` runs six scenarios and planted counterexamples on both backends (12 combinations) | verified |
| Scenario matrix (Kitty, virtual X11) | `xvfb-run -a cargo test --test ui_scenarios scenario_matrix_kitty_visible_text -- --ignored` passes all six scenarios on Kitty 0.51.1 under Xvfb; native screenshot capture is blocked because ImageMagick `convert` is absent | verified (visible text) / BLOCKED (native capture) |
| Twenty-round repeat | `a7_and_async_loading_repeat_twenty_rounds` (Persistent + PTY) and `..._kitty` under Xvfb pass 20/20 rounds for the float and async-loading scenarios on each backend | verified |
| Regions, matching and evidence | `cargo test --test ui_regions --test ui_protocol --test terminal_pty` covers B1-B8 (including a cross-backend grapheme/ZWJ/Nerd-font column and cursor matrix), capability declarations and terminal steps; Kitty B4 matrix runs under Xvfb; `cargo test --test ui_contract` covers C1-C3 over stdio and HTTP | verified |
| Resources and subscriptions | `cargo test --test resource_subscriptions` covers C4-C8 on stdio and HTTP, PTY resource reads, Kitty resource reads/subscriptions under Xvfb, eviction/pagination, TTL non-renewal, isolation and slow consumers; `cargo test --test ui_stress` covers 20 create/destroy rounds and A8 | verified |
| Desktop and blind Agent gates | Real macOS/Wayland desktop runs and independent blind Agent D3-D7 tasks were not executed in this environment | BLOCKED / unverified |


## Live debugging P0 installed workflows (2026-12-18)

`skills/shared/live-debug.md` is installed as
`nvim-debug/references/live-debug.md` and referenced from `nvim-debug`; the
shared safety and UI references now include live-capture consent and
observation-only UI scope rules. The deterministic installed-workflow check is
`python3 tests/live_debug_eval.py` (5/5 checks passed in this environment).

| Check | Command | Result |
| --- | --- | --- |
| Artifacts and installed reference resolution | `python3 tests/live_debug_eval.py`; `cargo test --test skills_catalog --test skills_install` | verified: shared live-debug expands only into nvim-debug, references resolve outside the source tree, installed JSON examples match `tools/list` parameters/actions |
| Clean install and old-version upgrade | `python3 tests/live_debug_eval.py` (A01); `cargo test --test skills_cli` | verified: clean directory with spaces/Chinese gets nine entries and no tenth shared skill; a simulated old `nvim-debug` conflicts without writes, `--force --dry-run` writes nothing, and `--force` restores current files while preserving user notes |
| Installed P0 workflow | `python3 tests/live_debug_eval.py` (A02) | verified scripted workflow: real target + MCP session records WinNew/WinClosed window id 1001 at receive sequences 1/2, local marker at sequence 3, reports caller unknown because the requested scopes were events/errors only and no call attribution was granted, and confirms cleanup |
| Refusal branches | `python3 tests/live_debug_eval.py` (A03) | verified: deny -> `authorization_denied`, timeout -> `authorization_timeout`, missing plugin -> `plugin_missing`, forged approval still denied; every branch leaves `capture: none`, genuine retry succeeds and skill forbids `exec_lua` bypass |
| Real PTY prompt and local revoke | `python3 tests/live_debug_eval.py` (A04) | verified: terminal Neovim displays target PID, `errors+events` capture scope, 30s/60s window and expiry; typing `y` grants capture; `:NvimMcpDebugStatus` shows active handle/scopes and `:NvimMcpDebugRevoke` clears it to `capture: none`; read after revoke returns `authorization_revoked` without evidence |
| Independent Agent audit and blind scoring | separate history-free evaluation environment | **not run here**: A02/A03 independent Agent audit and U12 blind cases require an evaluator/Agent outside this session; scripted checks do not substitute |

The PTY check emulates terminal replies to Neovim's startup capability/DSR
queries and sends real `y`, `:NvimMcpDebugStatus` and `:NvimMcpDebugRevoke`
input; it uses a disposable Neovim process and removes it after the run.


## P1 live debugging skill update (U11)

`skills/shared/lua-runtime-debug.md` expands only into the skills that
reference it: `nvim-debug`, `nvim-plugin-dev`, `nvim-config-fix`,
`nvim-performance` and `nvim-lsp-debug`. `skills/shared/live-debug.md` now
expands into `nvim-debug` and `nvim-plugin-dev`; the other seven entries are
unchanged in distribution and do not acquire new permissions. Shared
`connection-safety.md` carries remote SSH rules for all nine skills.

| Scenario | Evidence | Status |
| --- | --- | --- |
| K01 nine-skill offline install and shared reference resolution | `cargo test --test skills_catalog` (8 passed), `--test skills_cli` (12 passed), `--test skills_install` (14 passed); `python3 tests/live_debug_eval.py` (5/5); `scripts/check-skills-package.sh` (Cargo) | verified on U11 working tree |
| K02 old install + user changes, preview/conflict/force/reinstall | `tests/skills_install.rs`; `tests/live_debug_eval.py` A01; `scripts/check-skills-package.sh` | verified: conflict blocked writes, force dry-run wrote nothing, force preserved notes, reinstall skipped identical |
| K03 installed examples match `tools/list` schema and error recovery | `tests/live_debug_eval.py` A01 (installed examples including action=draft checked against `tools/list`); `tests/skills_catalog.rs` | verified |
| K04 new skill with old backend/plugin capability fallback | `tests/live_debug_eval.py` artifact contract (old-backend fallback + remote/capability guidance); `tests/debug_session.rs::s03_refusals_are_distinguishable_and_leave_no_session` (`plugin_incompatible`/`plugin_missing`); `references/lua-runtime-debug.md` | verified: new skill documents capability checks and never simulates missing attribution; new backend rejects old plugin |
| K05 Cargo and Nix packaged resources offline | `scripts/check-skills-package.sh`: Cargo package list + offline release build + nine-entry install passed (`skills_lua: 12 checks passed`); `nix` unavailable locally (`nix not found; Nix binary skipped`) | Cargo PASS; Nix BLOCKED (single channel is insufficient for K05 PASS) |

The P1 matrix target/success/failure boundaries are in
`docs/plans/2026-12-18-2323-feat-neovim-live-lua-debugging-plan.md`; evidence
is recorded in `docs/reports/live-debug-acceptance.md` after the candidate
checks run.
