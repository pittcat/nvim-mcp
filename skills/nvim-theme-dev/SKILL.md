---
name: nvim-theme-dev
description: Inspect Neovim theme colors and highlights read-only, trace where a cursor color comes from, enumerate palette usage, compare definition and screen-frame color changes in an isolated persistent sandbox, and check WCAG contrast. Use when the user works on a colorscheme, highlight groups, syntax colors or readable contrast. Use nvim-debug for general editor faults and nvim-plugin-dev for plugin code changes.
---

# Neovim theme and color development

This skill helps a theme author answer four questions without disturbing the
working editor: where does the color under the cursor come from, which other
groups share or link to it, which buffer and screen regions use each color,
and does a changed definition keep or improve contrast. Working-instance
queries are read-only; visual rendering and color changes are verified in an
isolated persistent sandbox.

Read `references/connection-safety.md` first. For remote hosts, Quickfix and
review lists, temporary traces or live capture, read
`references/connection-operations.md`. For sandbox frames, regions and the
behavior of read-only screen resources, read `references/ui-automation.md`.

## Workflow

1. **Pin the working instance.** Use the connection flow from `nvim-mcp` and
   keep the same `connection_id` for every read. Theme tools follow the same
   connection generation rules as other tools: a replaced or disconnected
   binding is rejected, never silently reused.
2. **Inspect the cursor once.** Call `theme_inspect_cursor` with only
   `connection_id`. It returns the theme name, current window and buffer,
   the cursor character and word, a zero-based buffer row and UTF-8 byte
   column, the zero-based screen position when a UI is attached (otherwise
   null with a reason), the window's highlight mapping, every layer at that
   position and link-resolved definitions. Use the returned `source` and
   `basis` on each record.
3. **Resolve groups and shared colors.** Call `theme_get_highlight` with a
   bounded `names` list to inspect raw definitions, link chains, resolved
   foreground/background/special colors, text styles and separate terminal
   indices. Call `theme_get_palette` to enumerate the current global
   highlight table deduplicated by color and classified by usage
   (`foreground`, `background`, `special`). Direct groups and real link
   aliases are reported separately; same-color independent definitions are
   never listed as link dependencies. Terminal-only colors stay in
   `cterm_index` records, and unset backgrounds carry an explicit reason
   instead of an invented HEX value.
4. **Inspect a buffer range.** Call `theme_inspect_region` with `window_id`
   and left-closed right-open `start` and `end` positions (`row` and UTF-8
   byte `col`). Each page samples at most 512 codepoints, excludes newlines,
   counts foreground and background colors separately plus unknown reasons,
   and merges adjacent codepoints with the same resolved attributes and
   sources into ranges. Counts are labelled as page scope; continue with the
   returned `next_cursor` until `complete` is true. An edit, buffer switch,
   reversed range, closed window or byte column inside a multibyte character
   is rejected rather than silently stitched together.
5. **Record definition changes.** For definition-level before/after evidence
   use `debug_snapshot` with the `highlights` section (or compare
   `theme_get_highlight` results for the same names). Snapshot diffs report
   added, removed and changed groups; keep the snapshot ids and collected
   times as evidence.
6. **Verify visual changes in a sandbox.** Create an isolated experiment with
   `debug_sandbox` `ui_backend: "persistent"` and a fixed scenario (same
   text, size, colorscheme and windows). Produce complete frames, then read
   one fixed frame with `theme_get_screen` using `experiment_id` and
   `frame_id`. Compare text, layout and resolved colors cell by cell. Never
   compare raw highlight attribute ids across frames or restarts because
   Neovim may reuse ids for different definitions; compare resolved colors
   and styles instead. If text or layout differs, report that the two frames
   are not directly comparable before drawing any color conclusion.
7. **Check contrast.** Select explicit foreground/background pairs from
   resolved definitions or fixed-frame attributes and call
   `theme_check_contrast` with `pairs` and an optional `threshold` from 1 to
   21 (default 4.5). Batch pairs carry `group`, foreground/background group
   names and `frame_id` so before/after rows stay aligned; source labels are
   preserved. Malformed HEX is a per-item `input_error`, and missing,
   transparent or unknown-source colors return `unknown` with a reason and
   no pass conclusion. The tool evaluates only the supplied pairs and never
   claims theme-wide accessibility compliance.

## Entry points and limits

| Task | Tool | Notes |
| --- | --- | --- |
| One-call cursor color context | `theme_inspect_cursor` | Read-only; no cursor movement |
| Resolve a batch of groups | `theme_get_highlight` | Maximum 256 names; per-item missing or cycle reason |
| List colors by usage | `theme_get_palette` | Paged; continuation bound to parameters, generation and definition digest |
| Count colors in a buffer range | `theme_inspect_region` | At most 512 codepoints per page; page-scoped counts |
| Read a fixed sandbox frame | `theme_get_screen` | Persistent experiments owned by this session only |
| Evaluate contrast pairs | `theme_check_contrast` | Maximum 128 pairs; explicit sRGB pairs only |

- `theme_get_palette` and `theme_inspect_region` return opaque continuation
  cursors. Re-read from the first page after `continuation_invalidated`;
  never concatenate pages after a definition, buffer, window or parameter
  change.
- `theme_get_screen` accepts only experiments owned by the current session.
  Cross-session and unknown experiment ids return the same
  `experiment_unavailable` error. Destroyed or expired experiments, stale
  generations, cross-experiment frames and evicted frames (`frame_evicted`) report
  explicit errors; do not substitute the latest frame for an evicted one. PTY, Kitty,
  temporary and color-less frames return `unsupported_capability`, so use a
  persistent sandbox for color evidence. Reading a frame never renews the
  sandbox lease.
- Regions use zero-based right-open display cells. A region starting or
  ending inside a wide-character continuation cell returns
  `region_boundary`; do not silently widen or shift it.
- Table cells and frames include `grid_default_colors` and `grid_background`
  separately from per-cell attributes. Cursor evidence is grid coordinates
  only; do not infer pixels under or around the cursor.
- All color records label `source` (`observed`, `inferred`, `unknown` or an
  explicit default) and `basis`. Never invent a HEX value when the backend
  lacks definitions, a parser is not attached, layers conflict at equal
  priority or a frame was evicted.

## Examples

Cursor inspection (AE1 style: two splits, different cursors):

```json
{"tool": "theme_inspect_cursor", "arguments": {"connection_id": "abc1234"}}
```

Batch resolution and palette continuation:

```json
{"tool": "theme_get_highlight", "arguments": {"connection_id": "abc1234", "names": ["DemoWord", "DemoColor", "Missing"]}}
```

```json
{"tool": "theme_get_palette", "arguments": {"connection_id": "abc1234", "limit": 50}}
```

Region inspection (bytes in UTF-8 columns):

```json
{"tool": "theme_inspect_region", "arguments": {"connection_id": "abc1234", "window_id": 1000, "start": {"row": 0, "col": 0}, "end": {"row": 2, "col": 8}, "limit": 512}}
```

Fixed frame read and contrast check (AE3 style):

```json
{"tool": "theme_get_screen", "arguments": {"experiment_id": "exp-0001", "frame_id": "sess:exp-0001:g1:f2", "region": {"row": 0, "col": 0, "width": 20, "height": 1}}}
```

```json
{"tool": "theme_check_contrast", "arguments": {"threshold": 4.5, "pairs": [{"id": "before", "foreground": {"color": "#000000", "source": "observed"}, "background": {"color": "#FFFFFF", "source": "observed"}}, {"id": "after", "foreground": "#FFFFFF", "background": "#FFFFFF"}]}}
```

## Failure handling and compatibility

- Permission or authorization denial stops the workflow. Do not bypass a
  refusal with `exec_lua` or by modifying the working instance. Theme tools
  never edit theme files, highlight groups, buffers or cursor state.
- When the server schema lacks a theme tool (for example an older server),
  report which capability is missing and use the available read-only probes
  (`debug_inspect_highlight`, `debug_snapshot` or `exec_lua` probes supplied
  by an existing skill). Do not fabricate colors or claim visual
  verification passed.
- When a sandbox lacks persistent color data, a frame is evicted or a
  continuation is invalidated, resample a fresh fixed scenario and record
  why the earlier evidence could not be reused.
- Keep existing screen resource behavior: `nvim://sandbox/{id}/screen` stays
  text-only and does not add color payloads. Color inspection uses the
  separate `theme_get_screen` tool.
