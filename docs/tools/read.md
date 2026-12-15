Read document content with universal document identification

Supports reading from:

- Buffer IDs (for currently open files)
- Project-relative paths (relative to project root)
- Absolute file paths

Parameters:

- `connection_id`: Target Neovim connection
- `document`: DocumentIdentifier specifying the target document
- `start`: Start line index (0-based, optional, default: 0)
- `end`: End line index, exclusive (0-based, optional, default: -1 for end of buffer)
- `expected`: Context observed earlier (optional). Contains `buffer_id`, `path`,
  and/or `changedtick`. The target verifies it in the same call before reading;
  a mismatch is refused with `error_type: "context_changed"` and
  `suggested_action: "re-read"` instead of returning text from a different
  buffer or revision.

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
