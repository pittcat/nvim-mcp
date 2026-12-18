# Shared UI automation guidance

This reference is distributed as `references/ui-automation.md` inside each
role skill (`nvim-mcp`, `nvim-debug`, `nvim-plugin-dev`, `nvim-config-fix`).
It holds the common scenarios, parameters, error recovery and compatibility
rules; each skill keeps its own scope and safety rules.

## Backends and capabilities

`debug_sandbox` plan/create report `ui_backend`, `refresh_basis` and
`capabilities.supports`. Check them before choosing a step; an unsupported
capability fails before side effects.

| Backend | Use for | Refresh basis | Notes |
| --- | --- | --- | --- |
| `persistent` | normal UI/floating-window work | `flush` (complete redraw) | grid cells, float geometry and mode assertions |
| `pty` | no-desktop terminal checks, simulated PNG | `parsed_output` (complete output chunk) | VT cells, cursor, no float geometry/mode assertions |
| `kitty` | real terminal window checks (desktop required) | `observable_change` | visible text with grapheme display columns; cursor only when `--add-cursor` parsed; no float geometry/mode assertions |
| `temporary` | legacy one-shot screen sampling | `flush` | unchanged old behavior; not exposed as a screen resource |

A missing Kitty binary or desktop is an environment failure, never a reason to
fall back to PTY and claim real rendering passed. `refresh_basis` on Kitty
cannot detect same-content redraws or transients between samples; do not claim
it can.

## Batch interaction

Drive an interaction in one `debug_sandbox` `action: "run"` step list. The
run stops at the first failing step and reports `failed_index`; later steps
are not executed. Prefer this over repeated polling or fixed sleeps.

```json
{
  "action": "run",
  "experiment_id": "exp-0001",
  "steps": [
    {"type": "keys", "keys": "ihello<Esc>"},
    {"type": "screen_wait", "condition": "text_present", "text": "hello", "timeout_ms": 2000},
    {"type": "screen_assert", "frame_id": "step:1", "line": 0, "col": 0, "text_at": "hello"}
  ]
}
```

Frame references:

- Explicit `frame_id` always names one immutable frame; a missing, evicted
  (32 frames / 16 MiB) or stale-generation reference fails instead of
  falling back to the latest frame.
- Inside one run, `frame_id`, `since`, `base` and `target` accept `step:N`
  where `N` is the zero-based index of a completed frame-producing step
  (`screen`, `screen_wait`; terminal `resize` also returns one). Forward
  references, non-frame steps and references from another run are rejected.
- A successful `screen_wait` keeps the matched frame id; later assertions on
  that reference still inspect the matched frame even if the screen changed.

Waiting semantics:

- `text_present` / `text_absent` check the current complete frame first, then
  each published frame in order. `text_absent` only proves absence in the
  current complete frame; to prove "appeared then disappeared", wait for
  appearance first.
- `changed` compares against the named `since`/`base` frame (or the frame at
  wait start). `next_refresh` follows the backend's `refresh_basis`.
- `idle` requires the full quiet window from the later of wait start and the
  last observable refresh; repeated static reads do not reset it.
- Destroying the experiment wakes waiters with cancellation. A closed terminal
  window/process reports `source_lost`, not text absence.

## Regions, columns and matching

- `region` is zero-based, right-open: `row`, `col`, `width`, `height`.
  Width and height must be positive and the rectangle must fit completely
  inside the frame. Starting or ending inside a wide-character continuation
  cell returns `region_boundary`; it is never silently expanded. A region read
  returns `range`/`region`, region `width`/`height`, `row_count`, exact
  `lines` (spaces preserved inside the rectangle), `frame_size` and the fixed
  `frame_id`.
- `line` + `col` keeps the legacy single-cell meaning. `text_at` with `line`
  and `col` checks literal continuous text starting at that display column
  (spaces preserved; no regex). It rejects a continuation column with
  `wide_char_boundary` and does not change old single-cell assertions.
- `pattern` and `text` are mutually exclusive. `pattern` is a regular
  expression matched per line inside the screen or region; matching never
  spans lines. Pattern size is limited to 4 KiB and compiled size to 1 MiB.
  Invalid, oversized or conflicting arguments fail before the step executes.
  Coordinate `text_at` is literal only.
- Kitty columns come from visible text grapheme clusters and display widths
  (`columns_source: "text_grapheme_width"`); PTY uses VT cells
  (`columns_source: "vt"`); persistent uses grid cells
  (`columns_source: "grid"`).

## Failure evidence and recovery

A failed assertion or timeout returns evidence from the same frame, not a
later re-read:

- `frame_id`, `backend`, `step`, `position` (region or line/col), `expected`,
  `actual`, `elapsed_ms` and `excerpt` (at most 5 lines / 4 KiB, UTF-8 safe,
  truncated flag, never containing text outside a requested region).
- A timeout with no complete frame sets `has_evidence: false`, `excerpt: null`
  and `actual: null`.
- Business failures (`verdict: "fail"` / `"invalid"`, step status `failed` /
  `timeout` / `error`) are returned in the structured result with stable
  `error_type` values. Invalid arguments, unsupported action-level
  capabilities and authorization failures stay JSON-RPC errors with
  `data.error_type`; they are not disguised as successful structured results.
- Input is sent at most once. Partial/unknown delivery reports accepted bytes
  and `uncertain` with `auto_retry: false`; do not replay input. `recover`
  sends one explicitly chosen control key and never replays prior input.
- Unsupported terminal capabilities (float geometry, mode, missing cursor)
  fail with `error_type: "unsupported_capability"` and the capability name.

## Structured results, resources and old clients

- `debug_sandbox`, `debug_reproduce_issue` and `debug_ui` declare
  `outputSchema` and return `structuredContent` generated from the same
  envelope object as the JSON text block. Old text-only clients keep working;
  new clients can read `structuredContent` directly without parsing text.
- `read_image` preserves content order: the JSON metadata text block first,
  then the MCP image block. `structuredContent` contains only metadata, never
  image bytes. Refused live operations return an error without screen content.
- Screen resources exist only for active managed experiments of the current
  session (persistent, PTY, Kitty; not temporary):
  `nvim://sandbox/{encoded_id}/screen` and
  `nvim://sandbox/{encoded_id}/frames/{encoded_frame_id}`. Each path segment is
  percent-encoded once; extra segments, malformed escapes and double-encoded
  segments are rejected.
- Screen reads are read-only: they do not renew the sandbox TTL and do not
  produce input. Resource text uses the 256 KiB frame budget; when truncated,
  use the returned `frame_id` and `next_cursor` with `screen` fixed-frame
  pagination. Fixed frames stay immutable across refreshes; evicted frames
  fail explicitly.
- Subscribe only to `.../screen`; fixed frames are not subscribable. Duplicate
  subscriptions share one listener, static screens emit no duplicate
  notifications, bursts coalesce to the latest state and the final update
  arrives within the subscription's delivery window; always re-read the
  resource after a notification. Unsubscribe/cancel, destroy, TTL expiry and
  disconnect stop watchers; slow consumers do not block other readers.
- Sessions are isolated: another HTTP session or stdio process cannot read,
  subscribe or cancel your sandbox resources, and errors do not reveal the
  other session's screen or existence.

## Live capture UI scope

`debug_session` with the `ui` capture scope attaches the server's own
temporary frame observer after the target's local capture confirmation. It is
observation-only: it never grants `debug_ui` input permission and never
attaches when the user denies or when the schema lacks the scope. While the
session is active, `status` publishes the latest complete frame's id,
dimensions, mode, cursor and lines; read that evidence before stopping when a
transient visual change matters. Stopping releases the observer and freezes
only the event timeline and any already captured copy; it does not keep the
working instance attached. Revocation, expiry, disconnect or target
replacement invalidates reads and waits immediately with no cached screen
content returned. Use `debug_sandbox` for repeatable visual scenarios with
waits, assertions and diffs, and use `debug_ui` only with its separate
explicit target/permission consent. Never use capture or a captured frame to
bypass a `debug_ui` refusal.

## Compatibility examples

- Legacy temporary screen steps keep working with no new required fields:
  `screen`, `screen_wait` with `text`, `screen_diff`, `screen_assert` with
  line/col or float geometry.
- A step written before regions/patterns still behaves the same; omit
  `region`, `pattern` and `text_at`.
- Old clients read `content[0].text`; new clients read `structuredContent`.
  Both decode to the same object for the three structured debug tools.
- Keep `debug_ui` scoped to an explicitly approved target, permission set and
  finite TTL. Never bypass a live refusal with `exec_lua`.
