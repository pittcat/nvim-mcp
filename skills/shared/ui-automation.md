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

## Color evidence from fixed frames

- Use `theme_get_screen` for explicit color evidence on a persistent sandbox
  frame. It reads only experiments owned by the current session, does not
  trigger terminal synchronization and does not renew the experiment lease.
  PTY, Kitty, temporary and color-less frames report `unsupported_capability`.
- Read the returned `frame_id`, `frame_size`, `region`, `cursor`,
  `grid_default_colors` and `grid_background` separately from `attributes`.
  Per-line runs carry display columns, widths, text and `hl_id`; the page
  attribute dictionary resolves each referenced id with foreground/background/
  special colors, styles and reverse applied last. Missing or undefined ids
  stay `unknown` with a reason. Cursor evidence is grid coordinates only: do
  not infer pixels under or around the cursor.
- `region` uses the same zero-based right-open `FrameRegion` rectangle as
  screen steps. A rectangle starting or ending inside a wide-character
  continuation cell returns `region_boundary`, never a silently shifted
  column.
- Page with `cursor` only on the resolved fixed frame: the continuation is
  bound to that frame and its parameters, and a newer frame can never mix into
  older pages. Frame eviction, stale generations, cross-experiment frames,
  closed or expired experiments report explicit error types instead of
  falling back to the latest frame.
- Existing screen resources keep their text-only payload. Color inspection is
  a separate tool surface; do not expect `nvim://sandbox/{id}/screen` pages to
  include attribute dictionaries.
- Compare definition changes with the `highlights` section of
  `debug_snapshot` or with `theme_get_highlight`; compare visual changes by
  aligning the same fixed scenario and text cells across two fixed frames and
  comparing resolved colors and styles. Never compare raw highlight attribute
  ids across frames or restarts: Neovim may reuse an id for a different
  definition. If text or layout differs, report that the frames are not
  directly comparable before concluding anything about color.
- Feed explicit foreground/background evidence from resolved definitions or
  fixed-frame attributes to `theme_check_contrast` with source labels and
  optional group/frame ids. Unknown or transparent evidence returns `unknown`;
  do not convert it into a pass. The contrast result covers only the supplied
  pairs, not the whole theme.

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

## Working-instance visible fault workflow

When the symptom is what the screen shows (text reconstruction, floating
windows, cursor/mode, menu state), collect frame evidence instead of inferring
from buffer text alone:

1. Prefer an isolated experiment. For a repeated interaction use
   `debug_sandbox` with `ui_backend: "persistent"`; for a one-off legacy
   snapshot use the default temporary `screen` step. Read the initial frame,
   send keys or run the interaction, then use `screen_wait` (`text_present`,
   `text_absent`, `next_refresh`, `changed`, `idle`) rather than fixed sleeps.
   Compare frames with `screen_diff` against an explicit baseline and fail
   with `screen_assert` (which also reports current-page float geometry and
   z-order occlusion). A timeout reports the condition and the last trusted
   frame; a stale or evicted frame reference must be reported and rebuilt, not
   silently replaced.
2. On the working instance, do not attach a grid UI without authorization.
   Use `debug_ui` only after the user explicitly approves the exact target and
   `observe`/`input` scope through the local `nvim-mcp.ui` prompt; detect
   revocation/expiry/disconnect as authorization failure. Never bypass a
   refusal with `exec_lua`.
3. For terminal/font/color faults or when RPC is blocked, use a separate
   `ui_backend: "pty"` (or dedicated `"kitty"`) experiment: `observe_terminal`
   and `capture` add independent evidence; `read_image` returns bytes only on
   explicit request; `recover` sends one selected control key and never
   replays prior input. Report missing glyphs, unavailable desktop or missing
   capture permission as unverified instead of accepting blank/box images.
4. For plugin/config faults use `debug_check_health` summary to distinguish
   missing installation, not-collected probes, partial failure and real
   errors; keep startup messages, provenance and duplicate counts.

Read the shared parameter and recovery contract below. For visible faults:

- Use `region` (`row`, `col`, `width`, `height`, zero-based right-open) and
  `text_at` for localized literal checks, and `pattern` for per-line regular
  expressions inside the screen or region (`pattern` and `text` are mutually
  exclusive; matching never crosses lines). Wide-character continuation cuts
  return `region_boundary` / `wide_char_boundary`; never silently widen the
  check.
- On terminal backends (`pty`, `kitty`), assert only visible terminal
  evidence. Float geometry, mode and an unavailable cursor return
  `unsupported_capability`; a closed terminal while waiting for text absence
  returns `source_lost`, not absence.
- Read failure evidence from the same frame (`frame_id`, `backend`, `step`,
  `position`, `expected`, `actual`, `elapsed_ms`, bounded `excerpt` up to 5
  lines / 4 KiB). A timeout without any complete frame has
  `has_evidence: false`. Keep the working instance read-only: verify
  repeated or invasive UI faults in a sandbox instead of attaching a live UI
  without explicit approval.
- Distinguish business failures (`verdict` / step status with stable
  `error_type`) from JSON-RPC protocol errors (invalid arguments, action-level
  unsupported capability, authorization refusal). Screen resources are
  read-only, session-isolated and do not renew TTL; subscribe only to
  `.../screen` and re-read after each coalesced notification.

## Live UI access and terminal evidence

UI automation in an isolated experiment is the default path. Prefer
`debug_sandbox` with `ui_backend: "persistent"` (or `"temporary"` for the
legacy one-shot snapshot) and `screen_wait`, `screen_diff` and `screen_assert`
over fixed sleeps, manual pixel guesses or repeated `exec_lua` polling.

Working-instance observation or input requires a separate explicit
authorization through `debug_ui`. Ask the user for the exact target,
permissions (`observe` and/or `input`), and a finite lifetime before calling
`action: "request"`. The local `nvim-mcp.ui` plugin must be installed on the
target and must show the consent prompt; never inject, fake or auto-approve it
in the user's working instance, and never pass caller-supplied approval fields
to bypass it. A handle is bound to the MCP session, target PID/servername,
connection generation and expiry; reconnect, revocation or expiry invalidates
it. Do not attempt to bypass a refused or revoked `debug_ui` authorization by
using `exec_lua`, `nvim_input` or another arbitrary-code tool against the
working instance. `input` permission allows arbitrary editor operations,
including discarding unsaved buffers: warn the user and only use it when
explicitly granted. `detach`/`revoke` releases only this server's own UI; never
close the working process or resize/restart the user's instance.

When a task needs independent terminal evidence, create a PTY or dedicated
Kitty experiment (`ui_backend: "pty"` or `"kitty"`) rather than attaching a
grid UI to a user terminal. Use `observe_terminal`, `capture`, `read_image`
and `recover` independently of the run operation lock and Neovim RPC. Never
replay input whose outcome is unknown (`status: "uncertain"`, `auto_retry:
false`); observe the terminal first and recover only with an explicit selected
control key. Native desktop capture must come from the verified dedicated
window; a missing desktop, missing permission, unverifiable Wayland source or
failed window identity check is reported as a gap, never replaced with a
simulated image or a full-screen grab. Report missing glyph coverage instead
of treating a valid PNG as a visual pass. Image metadata and default logs do
not contain PNG bytes, absolute paths or screen text; read bytes explicitly
with `read_image` only in the owning session.


## Regression evidence for UI faults

When a UI fault is minimized into a permanent regression, assert the plugin's
own completion signal with a bounded deadline and then read the independent
window/floating state; do not substitute main-grid text for floating-window
evidence. Generated mini.test files from `debug_reduce_repro export` use
explicit sizes, real input keys and fail-able assertions, and run offline with
`NVIM_PLUGIN_DEPS`. A missing capability (for example unavailable cursor or
floating geometry on a terminal backend) must be reported as missing, never
reconstructed from text.
