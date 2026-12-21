# Plan 01 diagnostics acceptance (2026-12-21)

Candidate workspace: branch `main` on baseline `2a76e07` plus uncommitted plan 01 changes.
Binary: `target/debug/nvim-mcp` (built with `cargo build --bin nvim-mcp`).
Environment: Linux x86_64, Rust 1.99.0, Neovim v0.13.0-dev-ac8459a, Python 3.12.3.

## Verification commands and results

| Command | Exit | Result |
| --- | --- | --- |
| `cargo build --bin nvim-mcp` | 0 | PASS |
| `cargo clippy --all-targets --all-features -- -D warnings` | 0 | PASS |
| `cargo test --lib server::diagnosis -- --show-output` | 0 | PASS (2 cache/cursor tests) |
| `cargo test --test skills_catalog --test skills_cli --test skills_install` | 0 | PASS (catalog + 12 CLI + 15 install tests) |
| `python3 tests/accept_diagnostics.py --suite deterministic --json` | 0 | PASS 23/23 (D01-D22, D24) |
| `python3 tests/accept_diagnostics.py --all --json` | 3 | D23 BLOCKED (real Agent blind evaluation) |
| `cargo fmt --all -- --check` | 1 | Pre-existing `vendor/vt100` formatting differences only; candidate Rust files formatted with `rustfmt --edition 2024` |

## Case summary

- D01-D22 and D24 deterministic variants: PASS (23/23). Covers mapping shadowing,
  mode mismatch, leader/expr resolution, window options, local command shadowing,
  discovered-vs-loaded plugins, reviewed plugin config layers, autocmd pattern
  matching, real local LSP attach/detach, two-instance PID isolation, context-change
  rejection, invalid-target validation before RPC, budget timeout partial results,
  4096-byte summary with full paging, revision diffs without body changes,
  eviction/cursor forgery, HTTP session isolation, stale connection replacement,
  redaction in both representations, tool-group filtering/direct-call denial,
  single-trigger async execution, skill preview/upgrade/idempotence, and four-instance
  concurrent rounds.
- D23 BLOCKED: requires 48 independent real Agent runs (8 questions x 2 versions x 3)
  with fixed model/client and isolated history. Rerun:
  `python3 tests/accept_diagnostics.py --case D23 --json` after supplying the real
  Agent harness. No simulated trajectories were counted.

## Key implementation

- `diagnose` tool (`src/server/diagnosis.rs`, `src/server/lua/debug/diagnosis.lua`):
  six topics, target/expected validation, sequential sampling with terminal
  context/fingerprint verification, budget enforcement without retry, stable
  evidence IDs, redaction before caching, per-session revision cache (32 versions,
  8 MiB, 60 s), signed paging cursors, expand/page without resampling, revision diffs.
- `--tool-group diagnostics` CLI filter in `src/main.rs`, `src/server/core.rs`,
  `src/server/resources.rs`.
- Shared SHA-256, redaction, bounded ZIP and atomic output utilities in
  `src/evidence.rs` (used by plans 02/03).
- Skills updated: `nvim-debug` (plus symptoms/plugin-state), `nvim-mcp`,
  `nvim-config-fix`, `nvim-lsp-debug`; docs updated in `docs/tools.md` and
  `docs/skills/setup.md`.

## Limits and open items

- D23 remains BLOCKED; efficiency thresholds (25% fewer calls, 30% fewer bytes,
  <=10% time increase) are not yet measured because no real Agent baseline was run.
- `vendor/vt100` formatting is pre-existing and left untouched.
