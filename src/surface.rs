#![allow(clippy::result_large_err)]

use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use rmpv::Value as RmpValue;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::neovim::{
    DocumentIdentifier, IdentityScope, NavigateOptions, NeovimClientTrait, Position,
    discovery::connect_candidate, identity::probe_identity, selection,
};

const SURFACE_LUA: &str = include_str!("./neovim/lua/surface.lua");
const REVIEW_LUA: &str = include_str!("./neovim/lua/review.lua");
const DEFAULT_HOOK_TIMEOUT_MS: u64 = 2000;
const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// Options shared by the open and hook commands.
#[derive(Debug, Clone)]
pub struct SurfaceOptions {
    /// User-configured project root that limits discovery and event paths.
    pub project: Option<PathBuf>,
    /// Explicit instance address, instead of project discovery.
    pub target: Option<String>,
    /// Explicit instance PID, instead of project discovery.
    pub pid: Option<u64>,
    /// Upper bound for the whole operation.
    pub timeout: Duration,
    /// Opt-in review marks for hook-triggered diffs
    pub marks: bool,
}

impl Default for SurfaceOptions {
    fn default() -> Self {
        Self {
            project: None,
            target: None,
            pid: None,
            timeout: Duration::from_millis(DEFAULT_HOOK_TIMEOUT_MS),
            marks: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u64>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct SurfaceFileResult {
    pub path: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_preserved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changedtick: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_changedtick: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_differs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark_batch_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marks_created: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark_counts: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark_attribution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marks_skipped_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SkipRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct HookReport {
    pub status: String,
    pub client: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<InstanceRef>,
    pub results: Vec<SurfaceFileResult>,
    pub skipped: Vec<SkipRecord>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct OpenReport {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<InstanceRef>,
    pub results: Vec<SurfaceFileResult>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct HookTarget {
    raw_path: String,
    operation: String,
    previous_raw: Option<String>,
    verification: Option<Value>,
}

#[derive(Debug, Clone, Default)]
struct ParsedEvent {
    client: String,
    event: Option<String>,
    tool: Option<String>,
    targets: Vec<HookTarget>,
    skipped: Vec<SkipRecord>,
    fatal: Option<String>,
}

fn sanitize_label(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

fn get_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(Value::String(text)) = obj.get(*key) {
            return Some(text);
        }
    }
    None
}

fn get_object<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    for key in keys {
        if let Some(Value::Object(value)) = obj.get(*key) {
            return Some(value);
        }
    }
    None
}

fn get_any<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(value) = obj.get(*key)
            && !value.is_null()
        {
            return Some(value);
        }
    }
    None
}

fn normalized_name(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn object_has_failure(obj: &Map<String, Value>, depth: u8) -> bool {
    if depth > 3 {
        return false;
    }
    for key in [
        "error",
        "errors",
        "error_message",
        "errorMessage",
        "failure",
        "failure_reason",
    ] {
        if let Some(value) = obj.get(key) {
            match value {
                Value::Null => {}
                Value::Bool(false) => {}
                Value::String(text) if text.is_empty() => {}
                Value::Array(items) if items.is_empty() => {}
                Value::Object(map) if map.is_empty() => {}
                _ => return true,
            }
        }
    }
    for key in ["is_error", "isError", "failed", "has_error"] {
        if obj.get(key).and_then(Value::as_bool) == Some(true) {
            return true;
        }
    }
    for key in ["success", "ok", "succeeded"] {
        if obj.get(key).and_then(Value::as_bool) == Some(false) {
            return true;
        }
    }
    for key in ["exit_code", "exitCode", "returncode", "return_code"] {
        if let Some(code) = obj.get(key).and_then(Value::as_i64)
            && code != 0
        {
            return true;
        }
    }
    if let Some(status) = get_str(obj, &["status", "result_status"]) {
        let lower = status.to_ascii_lowercase();
        if lower.contains("fail") || lower.contains("error") || lower.contains("cancel") {
            return true;
        }
    }
    for key in [
        "tool_response",
        "toolResponse",
        "response",
        "result",
        "output",
    ] {
        if let Some(Value::Object(inner)) = obj.get(key)
            && object_has_failure(inner, depth + 1)
        {
            return true;
        }
    }
    false
}

fn has_explicit_success(obj: &Map<String, Value>) -> bool {
    for key in ["success", "ok", "succeeded"] {
        if obj.get(key).and_then(Value::as_bool) == Some(true) {
            return true;
        }
    }
    for key in ["exit_code", "exitCode"] {
        if obj.get(key).and_then(Value::as_i64) == Some(0) {
            return true;
        }
    }
    for key in ["tool_response", "toolResponse", "response", "result"] {
        if let Some(Value::Object(inner)) = obj.get(key) {
            for key in ["success", "ok", "succeeded"] {
                if inner.get(key).and_then(Value::as_bool) == Some(true) {
                    return true;
                }
            }
            for key in ["exit_code", "exitCode"] {
                if inner.get(key).and_then(Value::as_i64) == Some(0) {
                    return true;
                }
            }
        }
    }
    false
}

fn event_name_is_success(name: &str) -> bool {
    let normalized = normalized_name(name);
    matches!(
        normalized.as_str(),
        "posttooluse"
            | "aftertooluse"
            | "posttoolcall"
            | "aftertoolcall"
            | "toolcompleted"
            | "toolusecompleted"
            | "postapplypatch"
            | "afterapplypatch"
    ) || (normalized.contains("post")
        && (normalized.contains("tool") || normalized.contains("patch")))
        || (normalized.starts_with("after")
            && (normalized.contains("tool") || normalized.contains("patch")))
}

fn infer_client(raw: Option<&str>, tool: Option<&str>) -> String {
    if let Some(raw) = raw {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("claude") {
            return "claude".to_string();
        }
        if lower.contains("codex") || lower.contains("openai") {
            return "codex".to_string();
        }
    }
    match tool.map(normalized_name).as_deref() {
        Some("edit") | Some("write") | Some("multiedit") => "claude".to_string(),
        Some("applypatch") | Some("applypatchtool") => "codex".to_string(),
        _ => "unknown".to_string(),
    }
}

#[derive(Debug, Clone)]
struct PatchOp {
    kind: String,
    path: String,
    move_to: Option<String>,
    removed: Vec<String>,
    added: Vec<String>,
}

fn parse_apply_patch(command: &str) -> Result<Vec<PatchOp>, String> {
    let mut saw_begin = false;
    let mut saw_end = false;
    let mut ops: Vec<PatchOp> = Vec::new();
    for raw_line in command.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line == "*** Begin Patch" {
            saw_begin = true;
            continue;
        }
        if line == "*** End Patch" {
            saw_end = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Add File:") {
            let path = rest.trim();
            if path.is_empty() {
                return Err("empty Add File path".to_string());
            }
            ops.push(PatchOp {
                kind: "add".to_string(),
                path: path.to_string(),
                move_to: None,
                removed: Vec::new(),
                added: Vec::new(),
            });
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Update File:") {
            let path = rest.trim();
            if path.is_empty() {
                return Err("empty Update File path".to_string());
            }
            ops.push(PatchOp {
                kind: "update".to_string(),
                path: path.to_string(),
                move_to: None,
                removed: Vec::new(),
                added: Vec::new(),
            });
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Delete File:") {
            let path = rest.trim();
            if path.is_empty() {
                return Err("empty Delete File path".to_string());
            }
            ops.push(PatchOp {
                kind: "delete".to_string(),
                path: path.to_string(),
                move_to: None,
                removed: Vec::new(),
                added: Vec::new(),
            });
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Move to:") {
            let destination = rest.trim();
            if destination.is_empty() {
                return Err("empty Move to path".to_string());
            }
            let Some(last) = ops.last_mut() else {
                return Err("Move to without a preceding file header".to_string());
            };
            if last.kind != "update" || last.move_to.is_some() {
                return Err("Move to must follow an Update File header".to_string());
            }
            last.move_to = Some(destination.to_string());
            continue;
        }
        if line.starts_with("@@") {
            continue;
        }
        if let Some(added) = line.strip_prefix('+')
            && let Some(last) = ops.last_mut()
        {
            last.added.push(added.to_string());
        } else if let Some(removed) = line.strip_prefix('-')
            && let Some(last) = ops.last_mut()
        {
            last.removed.push(removed.to_string());
        }
    }
    if !saw_begin || !saw_end || ops.is_empty() {
        return Err("patch is missing Begin/End markers or file headers".to_string());
    }
    Ok(ops)
}

fn parse_hook_input(input: &str) -> ParsedEvent {
    if input.len() > MAX_EVENT_BYTES {
        return ParsedEvent {
            fatal: Some("event_too_large".to_string()),
            ..Default::default()
        };
    }
    let value: Value = match serde_json::from_str(input) {
        Ok(value) => value,
        Err(_) => {
            return ParsedEvent {
                fatal: Some("invalid_json".to_string()),
                ..Default::default()
            };
        }
    };
    let Some(root) = value.as_object() else {
        return ParsedEvent {
            fatal: Some("invalid_event".to_string()),
            ..Default::default()
        };
    };
    // Some hosts wrap the hook payload; inspect the wrapper when the root has
    // no tool fields itself.
    let wrapped = if get_str(root, &["tool_name", "tool"]).is_none()
        && get_object(root, &["tool_input", "input"]).is_none()
    {
        get_object(root, &["payload", "hook", "data"])
            .or_else(|| root.get("event").and_then(Value::as_object))
    } else {
        None
    };
    let body = wrapped.unwrap_or(root);
    let lookup =
        |keys: &[&str]| -> Option<&str> { get_str(body, keys).or_else(|| get_str(root, keys)) };
    let event_name = lookup(&["hook_event_name", "event_name", "type"])
        .or_else(|| {
            if let Some(Value::String(event)) = body.get("event") {
                Some(event.as_str())
            } else if let Some(Value::String(event)) = root.get("event") {
                Some(event.as_str())
            } else {
                None
            }
        })
        .map(|s| sanitize_label(s, 80));
    let tool_raw = lookup(&["tool_name", "tool", "name"]).map(|s| sanitize_label(s, 80));
    let client_raw = lookup(&["client", "agent", "provider", "hook_source", "source"]);
    let client = infer_client(client_raw, tool_raw.as_deref());
    let tool_input = get_object(
        body,
        &["tool_input", "toolInput", "input", "args", "arguments"],
    )
    .or_else(|| {
        get_object(
            root,
            &["tool_input", "toolInput", "input", "args", "arguments"],
        )
    });
    let response = get_any(
        body,
        &[
            "tool_response",
            "toolResponse",
            "response",
            "result",
            "output",
        ],
    )
    .or_else(|| {
        get_any(
            root,
            &[
                "tool_response",
                "toolResponse",
                "response",
                "result",
                "output",
            ],
        )
    });
    let failed = object_has_failure(root, 0) || object_has_failure(body, 0);
    if failed {
        return ParsedEvent {
            client,
            event: event_name,
            tool: tool_raw,
            fatal: Some("failed_operation".to_string()),
            ..Default::default()
        };
    }
    match &event_name {
        Some(name) if !event_name_is_success(name) => {
            return ParsedEvent {
                client,
                event: event_name,
                tool: tool_raw,
                fatal: Some("unsupported_event".to_string()),
                ..Default::default()
            };
        }
        None => {
            let success = has_explicit_success(root)
                || body != root && has_explicit_success(body)
                || response.is_some_and(|value| {
                    value
                        .as_object()
                        .is_some_and(|map| has_explicit_success(map) && !object_has_failure(map, 0))
                });
            if !success {
                return ParsedEvent {
                    client,
                    event: None,
                    tool: tool_raw,
                    fatal: Some("unconfirmed_result".to_string()),
                    ..Default::default()
                };
            }
        }
        _ => {}
    }
    let Some(tool) = tool_raw.clone() else {
        return ParsedEvent {
            client,
            event: event_name,
            tool: None,
            fatal: Some("missing_tool".to_string()),
            ..Default::default()
        };
    };
    let Some(tool_input) = tool_input else {
        return ParsedEvent {
            client,
            event: event_name,
            tool: Some(tool),
            fatal: Some("missing_tool_input".to_string()),
            ..Default::default()
        };
    };
    let norm_tool = normalized_name(&tool);
    match norm_tool.as_str() {
        "edit" | "write" => {
            let path = get_str(tool_input, &["file_path", "filePath", "path", "file"])
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty());
            let Some(path) = path else {
                return ParsedEvent {
                    client,
                    event: event_name,
                    tool: Some(tool),
                    fatal: Some("missing_target_path".to_string()),
                    ..Default::default()
                };
            };
            let operation = if norm_tool == "write" {
                "write"
            } else {
                "edit"
            }
            .to_string();
            let verification = if norm_tool == "write" {
                get_str(tool_input, &["content"]).map(|content| {
                    Value::Object(
                        [
                            ("kind".to_string(), Value::String("write".to_string())),
                            ("content".to_string(), Value::String(content.to_string())),
                        ]
                        .into_iter()
                        .collect(),
                    )
                })
            } else {
                match (
                    get_str(tool_input, &["old_string", "oldString"]),
                    get_str(tool_input, &["new_string", "newString"]),
                ) {
                    (Some(old), Some(new)) => Some(Value::Object(
                        [
                            ("kind".to_string(), Value::String("edit".to_string())),
                            ("old".to_string(), Value::String(old.to_string())),
                            ("new".to_string(), Value::String(new.to_string())),
                        ]
                        .into_iter()
                        .collect(),
                    )),
                    _ => None,
                }
            };
            ParsedEvent {
                client,
                event: event_name,
                tool: Some(tool),
                targets: vec![HookTarget {
                    raw_path: path,
                    operation,
                    previous_raw: None,
                    verification,
                }],
                skipped: Vec::new(),
                fatal: None,
            }
        }
        "applypatch" | "applypatchtool" => {
            let command = get_str(tool_input, &["command", "patch", "input", "text"])
                .or_else(|| get_str(tool_input, &["apply_patch"]));
            let Some(command) = command else {
                return ParsedEvent {
                    client,
                    event: event_name,
                    tool: Some(tool),
                    fatal: Some("missing_patch_command".to_string()),
                    ..Default::default()
                };
            };
            match parse_apply_patch(command) {
                Ok(ops) => {
                    let mut targets = Vec::new();
                    for op in ops {
                        if op.kind == "delete" {
                            targets.push(HookTarget {
                                raw_path: op.path,
                                operation: "delete".to_string(),
                                previous_raw: None,
                                verification: None,
                            });
                            continue;
                        }
                        let verification = if op.removed.is_empty() && op.added.is_empty() {
                            None
                        } else {
                            Some(serde_json::json!({
                                "kind": "patch",
                                "removed": op.removed,
                                "added": op.added,
                            }))
                        };
                        if let Some(move_to) = op.move_to {
                            targets.push(HookTarget {
                                raw_path: move_to,
                                operation: "move".to_string(),
                                previous_raw: Some(op.path),
                                verification: None,
                            });
                            continue;
                        }
                        targets.push(HookTarget {
                            raw_path: op.path,
                            operation: op.kind,
                            previous_raw: None,
                            verification,
                        });
                    }
                    ParsedEvent {
                        client,
                        event: event_name,
                        tool: Some(tool),
                        targets,
                        skipped: Vec::new(),
                        fatal: None,
                    }
                }
                Err(detail) => ParsedEvent {
                    client,
                    event: event_name,
                    tool: Some(tool),
                    fatal: Some("invalid_patch".to_string()),
                    skipped: vec![SkipRecord {
                        reason: "invalid_patch".to_string(),
                        detail: Some(detail),
                        path: None,
                    }],
                    ..Default::default()
                },
            }
        }
        _ => ParsedEvent {
            client,
            event: event_name,
            tool: Some(tool),
            fatal: Some("unsupported_tool".to_string()),
            ..Default::default()
        },
    }
}

fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => result.push(prefix.as_os_str()),
            Component::RootDir => result.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() {
                    return None;
                }
            }
            Component::Normal(part) => result.push(part),
        }
    }
    Some(result)
}

fn resolve_without_touching(path: &Path) -> io::Result<PathBuf> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            return std::fs::canonicalize(path);
        }
        return std::fs::canonicalize(path);
    }
    let mut ancestor = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name().map(|name| name.to_os_string()) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no existing ancestor",
            ));
        };
        tail.push(name);
        if !ancestor.pop() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no existing ancestor",
            ));
        }
    }
    let mut resolved = std::fs::canonicalize(&ancestor)?;
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

fn contains_temporary_artifact(path: &Path) -> bool {
    path.components().any(|component| match component {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            name == ".nvim-mcp-tmp"
                || name.starts_with(".nvim-mcp-")
                || name.starts_with(".nvim-mcp.")
                || name.starts_with("nvim-mcp-sandbox-")
        }
        _ => false,
    })
}

fn validate_path(
    root: Option<&Path>,
    raw: &str,
    base_dir: &Path,
) -> Result<PathBuf, SurfaceFileResult> {
    let fallback = SurfaceFileResult {
        path: sanitize_label(raw, 4096),
        status: "skipped".to_string(),
        ..Default::default()
    };
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(SurfaceFileResult {
            reason: Some("invalid_path".to_string()),
            detail: Some("path is empty or contains a NUL byte".to_string()),
            ..fallback
        });
    }
    let raw_path = Path::new(raw);
    let joined = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        base_dir.join(raw_path)
    };
    let Some(lexical) = normalize_lexical(&joined) else {
        return Err(SurfaceFileResult {
            reason: Some("invalid_path".to_string()),
            detail: Some("path escapes the filesystem root".to_string()),
            ..fallback
        });
    };
    if contains_temporary_artifact(&lexical) {
        return Err(SurfaceFileResult {
            reason: Some("temporary_artifact".to_string()),
            detail: Some("temporary session artifacts are not accepted".to_string()),
            ..fallback
        });
    }
    let resolved = match resolve_without_touching(&lexical) {
        Ok(resolved) => resolved,
        Err(error) => {
            let reason = if std::fs::symlink_metadata(&lexical)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false)
            {
                "symlink_unresolved"
            } else {
                "path_unresolved"
            };
            return Err(SurfaceFileResult {
                reason: Some(reason.to_string()),
                detail: Some(error.to_string()),
                ..fallback
            });
        }
    };
    if let Some(root) = root {
        let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        if !resolved.starts_with(&canonical_root) {
            let is_symlink = std::fs::symlink_metadata(&lexical)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            return Err(SurfaceFileResult {
                reason: Some("path_outside_project".to_string()),
                detail: Some(if is_symlink {
                    "symlink resolves outside the configured project root".to_string()
                } else {
                    "path resolves outside the configured project root".to_string()
                }),
                ..fallback
            });
        }
    }
    if let Ok(metadata) = std::fs::metadata(&resolved)
        && !metadata.is_file()
    {
        return Err(SurfaceFileResult {
            reason: Some("not_regular_file".to_string()),
            detail: Some("target is not a regular file".to_string()),
            ..fallback
        });
    }
    Ok(resolved)
}

fn canonical_project_root(options: &SurfaceOptions) -> Result<PathBuf, String> {
    let raw = match &options.project {
        Some(project) => project.clone(),
        None => std::env::current_dir().map_err(|error| error.to_string())?,
    };
    let canonical = std::fs::canonicalize(&raw)
        .map_err(|error| format!("cannot resolve project root '{}': {error}", raw.display()))?;
    if !canonical.is_dir() {
        return Err(format!(
            "project root '{}' is not a directory",
            canonical.display()
        ));
    }
    Ok(canonical)
}

#[derive(Debug)]
enum InstanceFailure {
    NoInstance { reason: String },
    Ambiguous { candidates: Vec<String> },
    Changed,
    Unavailable { reason: String },
}

fn instance_failure_code(failure: &InstanceFailure) -> &'static str {
    match failure {
        InstanceFailure::NoInstance { .. } => "no_instance",
        InstanceFailure::Ambiguous { .. } => "ambiguous_instance",
        InstanceFailure::Changed => "instance_changed",
        InstanceFailure::Unavailable { .. } => "instance_unavailable",
    }
}

fn instance_failure_detail(failure: &InstanceFailure) -> String {
    match failure {
        InstanceFailure::NoInstance { reason } => reason.clone(),
        InstanceFailure::Ambiguous { candidates } => {
            format!("multiple matching instances: {}", candidates.join(", "))
        }
        InstanceFailure::Changed => {
            "the connected instance identity no longer matches the discovered instance".to_string()
        }
        InstanceFailure::Unavailable { reason } => reason.clone(),
    }
}

async fn connect_unique_instance(
    options: &SurfaceOptions,
    project_root: &Path,
) -> Result<
    (
        InstanceRef,
        std::sync::Arc<dyn NeovimClientTrait + Send + Sync>,
    ),
    InstanceFailure,
> {
    let mut criteria = selection::SelectionCriteria {
        target: options.target.clone(),
        pid: options.pid,
        ..Default::default()
    };
    if options.target.is_none() && options.pid.is_none() || options.project.is_some() {
        criteria.project = Some(project_root.to_string_lossy().into_owned());
    }
    let report = selection::resolve_instances(&criteria, false).await;
    let facts = match report.resolution {
        selection::SelectionResolution::Unique(facts) => facts,
        selection::SelectionResolution::Ambiguous(candidates) => {
            return Err(InstanceFailure::Ambiguous {
                candidates: candidates
                    .into_iter()
                    .map(|candidate| candidate.target)
                    .collect(),
            });
        }
        selection::SelectionResolution::NotFound { reason } => {
            return Err(InstanceFailure::NoInstance { reason });
        }
    };
    let client = connect_candidate(&facts.instance.target)
        .await
        .map_err(|error| InstanceFailure::Unavailable {
            reason: error.to_string(),
        })?;
    let scope = match crate::classify_target(&facts.instance.target) {
        crate::TargetKind::Tcp => IdentityScope::Remote,
        crate::TargetKind::Path => IdentityScope::Local,
    };
    let probe_timeout = Duration::from_millis(options.timeout.as_millis().clamp(100, 2000) as u64);
    let actual = probe_identity(client.as_ref(), scope, probe_timeout)
        .await
        .map_err(|error| InstanceFailure::Unavailable {
            reason: format!("identity probe failed: {error}"),
        })?;
    if !facts.instance.identity.is_same_instance(&actual) {
        let _ = client.disconnect().await;
        return Err(InstanceFailure::Changed);
    }
    Ok((
        InstanceRef {
            target: Some(facts.instance.target),
            pid: actual.pid.or(facts.instance.identity.pid),
        },
        client,
    ))
}

async fn run_surface_sync(
    client: &dyn NeovimClientTrait,
    files: &[PathBuf],
) -> Result<Vec<SurfaceFileResult>, String> {
    let entries: Vec<Value> = files
        .iter()
        .map(|path| Value::String(path.to_string_lossy().into_owned()))
        .collect();
    run_surface_sync_with(client, &entries, false).await
}

async fn run_surface_sync_with(
    client: &dyn NeovimClientTrait,
    files: &[Value],
    marks: bool,
) -> Result<Vec<SurfaceFileResult>, String> {
    let params = serde_json::json!({
        "op": "sync",
        "files": files,
        "marks": marks,
    });
    let result = client
        .execute_lua_with_args(SURFACE_LUA, vec![RmpValue::from(params.to_string())])
        .await
        .map_err(|error| error.to_string())?;
    let raw = result
        .as_str()
        .ok_or_else(|| "invalid sync result format".to_string())?;
    let envelope: Value =
        serde_json::from_str(raw).map_err(|error| format!("invalid sync JSON: {error}"))?;
    if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = envelope
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("sync failed");
        return Err(sanitize_label(message, 300));
    }
    let results = envelope
        .get("result")
        .and_then(|value| value.get("results"))
        .and_then(Value::as_array)
        .ok_or_else(|| "sync result is missing results".to_string())?;
    let mut parsed = Vec::with_capacity(results.len());
    for value in results {
        parsed.push(
            serde_json::from_value::<SurfaceFileResult>(value.clone())
                .map_err(|error| format!("invalid per-file result: {error}"))?,
        );
    }
    Ok(parsed)
}

#[allow(clippy::large_enum_variant)]
enum PendingTarget {
    Skipped(SurfaceFileResult),
    Sync {
        path: PathBuf,
        operation: String,
        previous_raw: Option<String>,
    },
}

fn hook_base_report(parsed: &ParsedEvent) -> HookReport {
    HookReport {
        status: "skipped".to_string(),
        client: parsed.client.clone(),
        event: parsed.event.clone(),
        tool: parsed.tool.clone(),
        instance: None,
        results: Vec::new(),
        skipped: parsed.skipped.clone(),
        warnings: Vec::new(),
    }
}

fn failed_pending(pending: Vec<PendingTarget>, code: &str, detail: &str) -> Vec<SurfaceFileResult> {
    pending
        .into_iter()
        .map(|item| match item {
            PendingTarget::Skipped(result) => result,
            PendingTarget::Sync {
                path,
                operation,
                previous_raw,
                ..
            } => SurfaceFileResult {
                path: path.to_string_lossy().into_owned(),
                status: "skipped".to_string(),
                reason: Some(code.to_string()),
                detail: Some(detail.to_string()),
                operation: Some(operation),
                previous_path: previous_raw,
                ..Default::default()
            },
        })
        .collect()
}

fn skipped_only_pending(pending: Vec<PendingTarget>) -> Vec<SurfaceFileResult> {
    pending
        .into_iter()
        .filter_map(|item| match item {
            PendingTarget::Skipped(result) => Some(result),
            PendingTarget::Sync { .. } => None,
        })
        .collect()
}

/// Handle one hook event read from standard input.
pub async fn handle_hook(options: &SurfaceOptions, input: &str) -> HookReport {
    let parsed = parse_hook_input(input);
    let mut report = hook_base_report(&parsed);
    if let Some(fatal) = &parsed.fatal {
        if report.skipped.is_empty() {
            report.skipped.push(SkipRecord {
                reason: fatal.clone(),
                detail: None,
                path: None,
            });
        }
        return report;
    }
    let project_root = match canonical_project_root(options) {
        Ok(root) => root,
        Err(error) => {
            report.skipped.push(SkipRecord {
                reason: "invalid_project_root".to_string(),
                detail: Some(error),
                path: None,
            });
            return report;
        }
    };
    let mut pending = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut syncable: Vec<(usize, PathBuf, Option<Value>)> = Vec::new();
    for target in &parsed.targets {
        let operation = target.operation.clone();
        if operation == "delete" {
            match validate_path(Some(&project_root), &target.raw_path, &project_root) {
                Ok(resolved) => pending.push(PendingTarget::Skipped(SurfaceFileResult {
                    path: resolved.to_string_lossy().into_owned(),
                    status: "skipped".to_string(),
                    reason: Some("delete_not_supported".to_string()),
                    detail: Some("delete operations are not refreshed automatically".to_string()),
                    operation: Some("delete".to_string()),
                    ..Default::default()
                })),
                Err(mut denied) => {
                    denied.operation = Some("delete".to_string());
                    pending.push(PendingTarget::Skipped(denied));
                }
            }
            continue;
        }
        let previous_result = target
            .previous_raw
            .as_deref()
            .map(|raw| validate_path(Some(&project_root), raw, &project_root));
        if let Some(Err(mut denied)) = previous_result {
            denied.operation = Some(operation.clone());
            pending.push(PendingTarget::Skipped(denied));
            continue;
        }
        let previous_canonical = match previous_result {
            Some(Ok(path)) => Some(path.to_string_lossy().into_owned()),
            _ => None,
        };
        match validate_path(Some(&project_root), &target.raw_path, &project_root) {
            Err(mut denied) => {
                denied.operation = Some(operation);
                pending.push(PendingTarget::Skipped(denied));
            }
            Ok(path) => {
                let key = path.to_string_lossy().into_owned();
                if !seen.insert(key) {
                    report.skipped.push(SkipRecord {
                        path: Some(path.to_string_lossy().into_owned()),
                        reason: "duplicate_target".to_string(),
                        detail: None,
                    });
                    continue;
                }
                let index = pending.len();
                pending.push(PendingTarget::Sync {
                    path: path.clone(),
                    operation,
                    previous_raw: previous_canonical,
                });
                syncable.push((index, path, target.verification.clone()));
            }
        }
    }

    if syncable.is_empty() {
        let mut results = skipped_only_pending(pending);
        report.results.append(&mut results);
        report.status = "completed".to_string();
        return report;
    }

    let work = async {
        let (instance, client) = connect_unique_instance(options, &project_root).await?;
        if options.marks {
            let define_params = serde_json::json!({ "op": "__define" });
            let _ = client
                .execute_lua_with_args(REVIEW_LUA, vec![RmpValue::from(define_params.to_string())])
                .await
                .map_err(|error| InstanceFailure::Unavailable {
                    reason: format!("review mark setup failed: {error}"),
                })?;
        }
        let files: Vec<PathBuf> = syncable.iter().map(|(_, path, _)| path.clone()).collect();
        let synced = if options.marks {
            let entries: Vec<Value> = syncable
                .iter()
                .map(|(_, path, verification)| {
                    let mut entry = serde_json::Map::new();
                    entry.insert(
                        "path".to_string(),
                        Value::String(path.to_string_lossy().into_owned()),
                    );
                    if let Some(verification) = verification {
                        entry.insert("verification".to_string(), verification.clone());
                    }
                    Value::Object(entry)
                })
                .collect();
            run_surface_sync_with(client.as_ref(), &entries, true)
                .await
                .map_err(|error| InstanceFailure::Unavailable { reason: error })?
        } else {
            run_surface_sync(client.as_ref(), &files)
                .await
                .map_err(|error| InstanceFailure::Unavailable { reason: error })?
        };
        let _ = client.disconnect().await;
        Ok::<(InstanceRef, Vec<SurfaceFileResult>), InstanceFailure>((instance, synced))
    };
    match tokio::time::timeout(options.timeout, work).await {
        Ok(Ok((instance, synced))) => {
            report.instance = Some(instance);
            report.status = "completed".to_string();
            // Lua returns one result per syncable file; align by position.
            let mut synced_iter = synced.into_iter();
            let mut results = Vec::with_capacity(pending.len() + syncable.len());
            for item in pending {
                match item {
                    PendingTarget::Skipped(skipped) => results.push(skipped),
                    PendingTarget::Sync {
                        path,
                        operation,
                        previous_raw,
                        ..
                    } => {
                        let mut result = synced_iter.next().unwrap_or_else(|| SurfaceFileResult {
                            path: path.to_string_lossy().into_owned(),
                            status: "error".to_string(),
                            reason: Some("missing_sync_result".to_string()),
                            ..Default::default()
                        });
                        if result.path.is_empty() {
                            result.path = path.to_string_lossy().into_owned();
                        }
                        result.operation = Some(operation);
                        result.previous_path = previous_raw;
                        results.push(result);
                    }
                }
            }
            report.results.extend(results);
        }
        Ok(Err(failure)) => {
            let code = instance_failure_code(&failure);
            let detail = instance_failure_detail(&failure);
            report.status = code.to_string();
            if matches!(failure, InstanceFailure::Ambiguous { .. }) {
                report.warnings.push(detail.clone());
            }
            let mut results = failed_pending(pending, code, &detail);
            report.results.append(&mut results);
        }
        Err(_) => {
            report.status = "timeout".to_string();
            let mut results =
                failed_pending(pending, "timeout", "hook operation exceeded its deadline");
            report.results.append(&mut results);
        }
    }
    report
}

/// Show explicit files using the focus-preserving navigation mode.
pub async fn open_files(
    options: &SurfaceOptions,
    files: &[PathBuf],
    line: u64,
    character: u64,
) -> OpenReport {
    let mut report = OpenReport::default();
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            report.status = "error".to_string();
            report
                .warnings
                .push(format!("cannot read current directory: {error}"));
            return report;
        }
    };
    let mut pending: Vec<PathBuf> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for file in files {
        let raw = file.to_string_lossy().to_string();
        match validate_path(None, &raw, &cwd) {
            Err(mut denied) => {
                denied.status = "error".to_string();
                report.results.push(denied);
            }
            Ok(path) => {
                if !path.is_file() {
                    let mut denied = SurfaceFileResult {
                        path: path.to_string_lossy().into_owned(),
                        status: "error".to_string(),
                        reason: Some("missing_file".to_string()),
                        detail: Some("file does not exist or is not a regular file".to_string()),
                        ..Default::default()
                    };
                    denied.path = raw;
                    report.results.push(denied);
                    continue;
                }
                let key = path.to_string_lossy().into_owned();
                if !seen.insert(key) {
                    continue;
                }
                pending.push(path);
            }
        }
    }
    if pending.is_empty() {
        report.status = "error".to_string();
        return report;
    }
    let project_root = match canonical_project_root(options) {
        Ok(root) => root,
        Err(error) => {
            report.status = "error".to_string();
            report.warnings.push(error);
            return report;
        }
    };
    let work = async {
        let (instance, client) = connect_unique_instance(options, &project_root).await?;
        let mut results = Vec::with_capacity(pending.len());
        let navigate_options = NavigateOptions {
            mode: Some("show".to_string()),
            force_split: false,
            center: false,
        };
        for path in &pending {
            match client
                .navigate_with_options(
                    DocumentIdentifier::AbsolutePath(path.clone()),
                    Position { line, character },
                    None,
                    navigate_options.clone(),
                )
                .await
            {
                Ok(result) => results.push(SurfaceFileResult {
                    path: path.to_string_lossy().into_owned(),
                    status: "shown".to_string(),
                    line: Some(result.line),
                    column: Some(result.column),
                    buffer_id: result.buffer_id,
                    window_id: result.window_id,
                    focus_preserved: result.focus_preserved,
                    ..Default::default()
                }),
                Err(error) => results.push(SurfaceFileResult {
                    path: path.to_string_lossy().into_owned(),
                    status: "error".to_string(),
                    reason: Some("navigate_failed".to_string()),
                    detail: Some(sanitize_label(&error.to_string(), 300)),
                    ..Default::default()
                }),
            }
        }
        let _ = client.disconnect().await;
        Ok::<(InstanceRef, Vec<SurfaceFileResult>), InstanceFailure>((instance, results))
    };
    match tokio::time::timeout(options.timeout, work).await {
        Ok(Ok((instance, opened))) => {
            report.instance = Some(instance);
            report.results.extend(opened);
            report.status = if report.results.iter().all(|result| result.status == "shown") {
                "completed".to_string()
            } else {
                "error".to_string()
            };
        }
        Ok(Err(failure)) => {
            report.status = instance_failure_code(&failure).to_string();
            report.warnings.push(instance_failure_detail(&failure));
            for path in pending {
                report.results.push(SurfaceFileResult {
                    path: path.to_string_lossy().into_owned(),
                    status: "error".to_string(),
                    reason: Some(report.status.clone()),
                    ..Default::default()
                });
            }
        }
        Err(_) => {
            report.status = "timeout".to_string();
            for path in pending {
                report.results.push(SurfaceFileResult {
                    path: path.to_string_lossy().into_owned(),
                    status: "error".to_string(),
                    reason: Some("timeout".to_string()),
                    detail: Some("open operation exceeded its deadline".to_string()),
                    ..Default::default()
                });
            }
        }
    }
    report
}
