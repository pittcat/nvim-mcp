//! Non-blocking breakpoint management for a live capture session (U8).
//!
//! Breakpoints are only accepted when the session explicitly carries the
//! `variables` scope and names authorized files/roots and variable names at
//! consent time. Rust validates paths, executable lines, source baselines and
//! counters; the target hook freezes a bounded raw copy at each hit and then
//! continues immediately without blocking the editor.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use rmcp::{ErrorData as McpError, model::CallToolResult};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::core::NeovimMcpServer;

use super::live::plugin_call;
use super::recording::{CaptureScope, RecordingSession, denied, session_by_id};
use super::{envelope, tool_result};

const DEFAULT_MAX_HITS: u64 = 1;
const MAX_HITS: u64 = 5;

#[derive(Debug, Clone)]
pub(crate) struct StoredBreakpoint {
    pub id: String,
    pub file: String,
    pub canonical_file: String,
    pub line: u64,
    pub fields: Vec<String>,
    pub max_hits: u64,
    pub hit_count: u64,
    pub digest: Option<String>,
    pub size: u64,
    pub mtime_ms: Option<u64>,
    pub created_at_ms: u64,
}

#[derive(Debug, Default)]
pub(crate) struct BreakpointStore {
    pub counter: u64,
    pub entries: BTreeMap<String, StoredBreakpoint>,
    pub source_changed_hits: BTreeSet<String>,
}

impl BreakpointStore {
    pub fn next_id(&mut self) -> String {
        self.counter += 1;
        format!("bp-{:04}", self.counter)
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BreakpointAction {
    Set,
    List,
    Remove,
    Clear,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DebugBreakpointRequest {
    /// Breakpoint action: set, list, remove or clear
    pub action: BreakpointAction,
    /// Capture session returned by debug_session start
    pub session_id: String,
    /// Authorized source file (required for set)
    pub file: Option<String>,
    /// One-based executable source line (required for set)
    pub line: Option<u64>,
    /// Variable names to capture; defaults to all scope-authorized names
    pub fields: Option<Vec<String>>,
    /// Maximum hits before automatic removal (default 1, maximum 5)
    pub max_hits: Option<u64>,
    /// Breakpoint identifier for remove
    pub breakpoint_id: Option<String>,
}

fn parse_filter_paths(filters: Option<&Value>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut files = Vec::new();
    let mut roots = Vec::new();
    let mut names = Vec::new();
    let Some(variables) = filters.and_then(|f| f.get("variables")) else {
        return (files, roots, names);
    };
    if let Some(object) = variables.as_object() {
        for key in ["files", "include"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(path) = item.as_str()
                        && !path.is_empty()
                    {
                        files.push(path.to_string());
                    }
                }
                break;
            }
        }
        for key in ["roots", "include_roots"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(path) = item.as_str()
                        && !path.is_empty()
                    {
                        roots.push(path.to_string());
                    }
                }
                break;
            }
        }
        for key in ["names", "fields"] {
            if let Some(items) = object.get(key).and_then(Value::as_array) {
                for item in items {
                    if let Some(name) = item.as_str()
                        && !name.is_empty()
                    {
                        names.push(name.to_string());
                    }
                }
                break;
            }
        }
    }
    (files, roots, names)
}

pub(crate) fn variables_filters_configured(filters: Option<&Value>) -> bool {
    let (files, roots, names) = parse_filter_paths(filters);
    !names.is_empty() && (!files.is_empty() || !roots.is_empty())
}

pub(crate) fn authorized_variable_names(session: &RecordingSession) -> Vec<String> {
    parse_filter_paths(session.filters.as_ref())
        .2
        .into_iter()
        .filter(|name| !denied_variable_name(name))
        .collect()
}

pub(crate) fn denied_variable_name(name: &str) -> bool {
    let normalized: String = name
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "apikey",
        "credential",
        "privatekey",
    ]
    .iter()
    .any(|part| normalized.contains(part))
}

fn normalize_path(raw: &str, cwd: Option<&str>) -> Option<PathBuf> {
    let path = Path::new(raw);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        Path::new(cwd?).join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::RootDir => out.push(Path::new("/")),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

pub(crate) fn file_authorized(
    session: &Arc<RecordingSession>,
    normalized: &Path,
    canonical: &Path,
) -> bool {
    // Authorization compares resolved real paths component by component.
    // A path that cannot be canonicalized is never authorized by lexical prefix.
    let (files, roots, _) = parse_filter_paths(session.filters.as_ref());
    let cwd = session.identity.cwd.as_deref();
    for raw in files {
        let Some(path) = normalize_path(&raw, cwd) else {
            continue;
        };
        let Ok(resolved) = std::fs::canonicalize(&path) else {
            continue;
        };
        if resolved == canonical {
            return true;
        }
    }
    for raw in roots {
        let Some(root) = normalize_path(&raw, cwd) else {
            continue;
        };
        let Ok(resolved_root) = std::fs::canonicalize(&root) else {
            continue;
        };
        if canonical == resolved_root || canonical.starts_with(&resolved_root) {
            return true;
        }
    }
    let _ = normalized;
    false
}

fn non_executable_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("--") {
        return true;
    }
    let code = trimmed.split("--").next().unwrap_or("").trim();
    if code.is_empty() {
        return true;
    }
    code.starts_with("function ")
        || code.starts_with("local function ")
        || code == "end"
        || code.starts_with("end ")
        || code.starts_with("end)")
        || code.starts_with("end,")
        || code == "else"
        || code.starts_with("else ")
        || code.starts_with("elseif ")
        || code == "}"
        || code == "})"
        || code == "),"
        || code == "{"
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// Whether the file on disk still matches the content baseline captured when
/// the breakpoint was created.
pub(crate) fn stored_source_changed(stored: &StoredBreakpoint) -> bool {
    match file_fingerprint(Path::new(&stored.canonical_file)) {
        Ok((digest, size, mtime_ms, _)) => {
            digest != stored.digest || size != stored.size || mtime_ms != stored.mtime_ms
        }
        Err(_) => true,
    }
}

fn file_fingerprint(path: &Path) -> Result<(Option<String>, u64, Option<u64>, u64), String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("source file unavailable: {error}"))?;
    let size = metadata.len();
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64);
    let contents = std::fs::read_to_string(path)
        .map_err(|error| format!("source file could not be read: {error}"))?;
    let line_count = contents.lines().count() as u64;
    let digest = Some(blake3::hash(contents.as_bytes()).to_hex().to_string());
    Ok((digest, size, mtime_ms, line_count))
}

fn target_json(session: &RecordingSession) -> Value {
    json!({
        "session_id": session.id,
        "mcp_session_id": session.mcp_session_id,
        "handle_id": session.handle_id,
        "connection_id": session.connection.connection_id,
    })
}

fn runtime_error(
    error: super::live::LiveDenied,
    session: &Arc<RecordingSession>,
    extra: Value,
) -> McpError {
    let mut data = json!({
        "session_id": session.id,
        "handle_id": session.handle_id,
    });
    if let (Some(map), Value::Object(extra)) = (data.as_object_mut(), extra) {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    denied(error.code, error.message, data)
}

pub async fn handle_debug_breakpoint(
    server: &NeovimMcpServer,
    request: DebugBreakpointRequest,
) -> Result<CallToolResult, McpError> {
    let session = session_by_id(server, &request.session_id)?;
    match request.action {
        BreakpointAction::Set => set_breakpoint(server, &session, request).await,
        BreakpointAction::List => list_breakpoints(server, &session).await,
        BreakpointAction::Remove => remove_breakpoint(server, &session, request).await,
        BreakpointAction::Clear => clear_breakpoints(server, &session).await,
    }
}

async fn set_breakpoint(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
    request: DebugBreakpointRequest,
) -> Result<CallToolResult, McpError> {
    super::recording::prepare_recording(server, session).await?;
    if !session.scopes.contains(&CaptureScope::Variables) {
        return Err(denied(
            "scope_denied",
            "the variables capture scope was not granted for this session",
            json!({ "session_id": session.id, "required_scope": "variables" }),
        ));
    }
    let authorized = authorized_variable_names(session);
    if authorized.is_empty() {
        return Err(denied(
            "scope_denied",
            "no variable names were authorized for this session",
            json!({ "session_id": session.id }),
        ));
    }
    let requested_fields = request.fields.unwrap_or_default();
    let fields: Vec<String> = if requested_fields.is_empty() {
        authorized.clone()
    } else {
        let mut unique = Vec::new();
        for field in requested_fields {
            if field.is_empty() {
                return Err(denied(
                    "invalid_params",
                    "variable field names must not be empty",
                    json!({ "session_id": session.id }),
                ));
            }
            if denied_variable_name(&field) {
                return Err(denied(
                    "denied_variable",
                    format!("variable `{field}` matches the sensitive-field deny list"),
                    json!({ "session_id": session.id, "field": field }),
                ));
            }
            if !authorized.iter().any(|allowed| allowed == &field) {
                return Err(denied(
                    "unauthorized_variable",
                    format!("variable `{field}` was not authorized by the capture session"),
                    json!({
                        "session_id": session.id,
                        "field": field,
                        "authorized_names": authorized,
                    }),
                ));
            }
            if !unique.contains(&field) {
                unique.push(field);
            }
        }
        unique
    };
    if fields.len() > 64 {
        return Err(denied(
            "invalid_params",
            "at most 64 variable names may be captured at one breakpoint",
            json!({ "session_id": session.id }),
        ));
    }
    let file_raw = request.file.ok_or_else(|| {
        denied(
            "invalid_params",
            "file is required for breakpoint set",
            json!({ "session_id": session.id }),
        )
    })?;
    let cwd = session.identity.cwd.as_deref();
    let normalized = normalize_path(&file_raw, cwd).ok_or_else(|| {
        denied(
            "invalid_params",
            "file path could not be resolved against the target working directory",
            json!({ "session_id": session.id, "file": file_raw }),
        )
    })?;
    let canonical = match std::fs::canonicalize(&normalized) {
        Ok(canonical) => canonical,
        Err(error) => {
            return Err(denied(
                "path_outside_scope",
                format!("the breakpoint file could not be resolved: {error}"),
                json!({
                    "session_id": session.id,
                    "file": normalized.display().to_string(),
                }),
            ));
        }
    };
    if !file_authorized(session, &normalized, &canonical) {
        return Err(denied(
            "path_outside_scope",
            "the breakpoint file is outside the authorized variables files/roots",
            json!({
                "session_id": session.id,
                "file": normalized.display().to_string(),
                "canonical": canonical.display().to_string(),
            }),
        ));
    }
    let line = request.line.ok_or_else(|| {
        denied(
            "invalid_params",
            "line is required for breakpoint set",
            json!({ "session_id": session.id }),
        )
    })?;
    if line == 0 {
        return Err(denied(
            "line_out_of_range",
            "line numbers are one-based and must be positive",
            json!({ "session_id": session.id, "line": line }),
        ));
    }
    let (digest, size, mtime_ms, line_count) = file_fingerprint(&canonical).map_err(|message| {
        denied(
            "source_missing",
            message,
            json!({ "session_id": session.id, "file": canonical.display().to_string() }),
        )
    })?;
    if line > line_count {
        return Err(denied(
            "line_out_of_range",
            format!("line {line} is beyond the file's {line_count} lines"),
            json!({
                "session_id": session.id,
                "line": line,
                "line_count": line_count,
            }),
        ));
    }
    let source_text = std::fs::read_to_string(&canonical).unwrap_or_default();
    let target_line = source_text
        .lines()
        .nth((line - 1) as usize)
        .unwrap_or_default();
    if non_executable_line(target_line) {
        return Err(denied(
            "non_executable_line",
            format!("line {line} is blank, a comment, or a non-executable declaration"),
            json!({
                "session_id": session.id,
                "line": line,
                "text": target_line.trim(),
            }),
        ));
    }
    if session.source_baseline_check(&canonical) == Some(false) {
        return Err(denied(
            "source_changed",
            "the source file differs from its capture-start snapshot; reload the fixture in a trusted copy before setting a breakpoint",
            json!({ "session_id": session.id, "file": canonical.display().to_string() }),
        ));
    }
    let max_hits = request
        .max_hits
        .unwrap_or(DEFAULT_MAX_HITS)
        .clamp(DEFAULT_MAX_HITS, MAX_HITS);
    let breakpoint_id = {
        let mut store = session
            .breakpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.next_id()
    };
    let mut aliases = vec![normalized.display().to_string()];
    let canonical_string = canonical.display().to_string();
    if canonical_string != aliases[0] {
        aliases.push(canonical_string.clone());
    }
    let options = json!({
        "breakpoint_id": breakpoint_id,
        "file": normalized.display().to_string(),
        "aliases": aliases,
        "line": line,
        "names": fields,
        "max_hits": max_hits,
    });
    let result = plugin_call(
        &session.dedicated,
        "capture_breakpoint_set",
        vec![json!(session.handle_id), options],
        std::time::Duration::from_millis(800),
    )
    .await;
    let runtime_value = match result {
        Ok(value) => value,
        Err(error) => {
            return Err(runtime_error(
                error,
                session,
                json!({ "breakpoint_id": breakpoint_id }),
            ));
        }
    };
    let created_at_ms = now_ms();
    let stored = StoredBreakpoint {
        id: breakpoint_id.clone(),
        file: normalized.display().to_string(),
        canonical_file: canonical.display().to_string(),
        line,
        fields: fields.clone(),
        max_hits,
        hit_count: 0,
        digest,
        size,
        mtime_ms,
        created_at_ms,
    };
    session
        .breakpoints
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .insert(breakpoint_id.clone(), stored);
    let mut data = json!({
        "breakpoint_id": breakpoint_id,
        "state": runtime_value.get("state").cloned().unwrap_or(json!("pending")),
        "file": normalized.display().to_string(),
        "canonical_file": canonical.display().to_string(),
        "line": line,
        "fields": fields,
        "max_hits": max_hits,
        "hit_count": 0,
        "source": {
            "size": size,
            "mtime_ms": mtime_ms,
            "line_count": line_count,
            "loaded_version": "unverified",
            "verified": false,
            "reason": "the breakpoint binds when the target executes this source path; file changes after binding are reported as source_changed",
        },
        "hook_state": runtime_value.get("hook_state").cloned().unwrap_or(json!("owned")),
        "mask": runtime_value.get("mask"),
    });
    if let Some(object) = data.as_object_mut() {
        object.insert("created_at_ms".to_string(), json!(created_at_ms));
    }
    tool_result(envelope(
        target_json(session),
        data,
        vec!["breakpoints are non-blocking: the target snapshot is copied and execution continues immediately".to_string()],
        None,
    ))
}

async fn list_breakpoints(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
) -> Result<CallToolResult, McpError> {
    super::recording::prepare_recording(server, session).await?;
    let result = plugin_call(
        &session.dedicated,
        "capture_breakpoint_list",
        vec![json!(session.handle_id)],
        std::time::Duration::from_millis(800),
    )
    .await;
    let runtime_value = match result {
        Ok(value) => value,
        Err(error) => return Err(runtime_error(error, session, json!({}))),
    };
    let runtime_list = runtime_value
        .get("breakpoints")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let stored_entries: Vec<StoredBreakpoint> = session
        .breakpoints
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entries
        .values()
        .cloned()
        .collect();
    let mut list = Vec::new();
    let mut changed_ids = Vec::new();
    for runtime_bp in runtime_list {
        let id = runtime_bp
            .get("breakpoint_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let Some(stored) = stored_entries.iter().find(|entry| entry.id == id) else {
            continue;
        };
        let mut state = runtime_bp
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("pending")
            .to_string();
        let source_changed = stored_source_changed(stored);
        let mut hit_count = runtime_bp
            .get("hit_count")
            .and_then(Value::as_u64)
            .unwrap_or(stored.hit_count);
        if source_changed && state != "source_changed" {
            state = "source_changed".to_string();
            changed_ids.push(id.clone());
            hit_count = runtime_bp
                .get("hit_count")
                .and_then(Value::as_u64)
                .unwrap_or(stored.hit_count);
        }
        list.push(json!({
            "breakpoint_id": id,
            "file": stored.file,
            "canonical_file": stored.canonical_file,
            "line": stored.line,
            "state": state,
            "bound": runtime_bp.get("bound").cloned().unwrap_or(json!(false)),
            "active": runtime_bp.get("active").cloned().unwrap_or(json!(false)),
            "hit_count": hit_count,
            "max_hits": stored.max_hits,
            "fields": stored.fields,
            "source_changed": source_changed,
            "created_at_ms": stored.created_at_ms,
        }));
    }
    for id in &changed_ids {
        let _ = plugin_call(
            &session.dedicated,
            "capture_breakpoint_remove",
            vec![json!(session.handle_id), json!(id)],
            std::time::Duration::from_millis(500),
        )
        .await;
    }
    list.sort_by(|a, b| {
        a["breakpoint_id"]
            .as_str()
            .cmp(&b["breakpoint_id"].as_str())
    });
    let warnings = if changed_ids.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "source changed after breakpoint creation for: {}; those breakpoints were removed and reported as source_changed",
            changed_ids.join(", ")
        )]
    };
    tool_result(envelope(
        target_json(session),
        json!({
            "breakpoints": list,
            "count": list.len(),
            "hits_retained": runtime_value.get("hits_retained").cloned().unwrap_or(json!(0)),
            "hits_evicted": runtime_value.get("hits_evicted").cloned().unwrap_or(json!(0)),
            "max_hits_retained": runtime_value.get("max_hits_retained").cloned().unwrap_or(json!(16)),
            "hook_state": runtime_value.get("hook_state").cloned().unwrap_or(json!("owned")),
        }),
        warnings,
        None,
    ))
}

async fn remove_breakpoint(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
    request: DebugBreakpointRequest,
) -> Result<CallToolResult, McpError> {
    super::recording::prepare_recording(server, session).await?;
    let breakpoint_id = request.breakpoint_id.ok_or_else(|| {
        denied(
            "invalid_params",
            "breakpoint_id is required for breakpoint remove",
            json!({ "session_id": session.id }),
        )
    })?;
    let result = plugin_call(
        &session.dedicated,
        "capture_breakpoint_remove",
        vec![json!(session.handle_id), json!(breakpoint_id)],
        std::time::Duration::from_millis(800),
    )
    .await;
    let runtime_value = match result {
        Ok(value) => value,
        Err(error) => {
            return Err(runtime_error(
                error,
                session,
                json!({ "breakpoint_id": breakpoint_id }),
            ));
        }
    };
    let removed = runtime_value
        .get("removed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if removed {
        session
            .breakpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .remove(&breakpoint_id);
    }
    tool_result(envelope(
        target_json(session),
        json!({
            "breakpoint_id": breakpoint_id,
            "removed": removed,
        }),
        Vec::new(),
        None,
    ))
}

async fn clear_breakpoints(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
) -> Result<CallToolResult, McpError> {
    super::recording::prepare_recording(server, session).await?;
    let result = plugin_call(
        &session.dedicated,
        "capture_breakpoint_clear",
        vec![json!(session.handle_id)],
        std::time::Duration::from_millis(800),
    )
    .await;
    let runtime_value = match result {
        Ok(value) => value,
        Err(error) => return Err(runtime_error(error, session, json!({}))),
    };
    let mut store = session
        .breakpoints
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    store.entries.clear();
    tool_result(envelope(
        target_json(session),
        json!({
            "cleared": runtime_value.get("cleared").cloned().unwrap_or(json!(0)),
            "breakpoint_ids": runtime_value.get("breakpoint_ids").cloned().unwrap_or(json!([])),
        }),
        Vec::new(),
        None,
    ))
}
