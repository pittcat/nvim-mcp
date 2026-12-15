Read document content with universal document identification

Supports reading from:

- Buffer IDs (for currently open files)
- Project-relative paths (relative to project root)
- Absolute file paths

Parameters:

- `connection_id`: Target Neovim connection
- `document`: DocumentIdentifier specifying the target document
- `start`: Start line index (0-based, inclusive, optional, default: 0)
- `end`: End line index (0-based, exclusive, optional, default: -1 for end of
  document). The same range applies to buffer IDs, project-relative paths and
  absolute paths. `-1` resolves to the document's line count. A valid empty
  range such as `[1, 1)` or `[0, 0)` returns empty text.
- `expected`: Context observed earlier (optional). Contains `buffer_id`, `path`,
  and/or `changedtick`. The target verifies it in the same call before reading;
  a mismatch is refused with `error_type: "context_changed"` and
  `suggested_action: "re-read"` instead of returning text from a different
  buffer or revision.
- `buffer_id: 0` means the current buffer. Path identifiers read the saved
  file on disk; unsaved changes appear only when reading by buffer ID.

Errors:

- A negative `start`, `end < -1`, a reversed range (`start > end`) or a range
  past the line count is a parameter error (`invalid_params`) whose message
  includes the requested range and the document line count. Ranges are no
  longer silently clamped: callers that relied on out-of-range reads returning
  partial or empty text must clamp using `list_buffers` line counts or handle
  the error first.
- An invalid or unloaded buffer returns a parameter error with
  `error_type: "invalid_buffer"` and a reason naming the buffer id.

Examples:

```json
// Read entire buffer
{"connection_id": "abc123", "document": {"buffer_id": 0}}

// Read the same buffer only if it is still at the observed revision
{"connection_id": "abc123", "document": {"buffer_id": 0},
 "expected": {"buffer_id": 0, "changedtick": 7}}

// Read specific line range from project file
{"connection_id": "abc123", "document": {"project_relative_path": "src/main.rs"},
 "start": 5, "end": 15}

// Read from absolute path
{"connection_id": "abc123", "document": {"absolute_path": "/home/user/project/src/main.rs"}}
```
