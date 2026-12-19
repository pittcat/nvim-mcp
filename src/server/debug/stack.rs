//! Frozen stack, scope and variable reads for breakpoint hits (U8).
//!
//! Every read is bound to a session, hit id, frame id and scope reference.
//! Variables were copied raw at the hit and are filtered again against the
//! session's authorized name list before returning; no live evaluation or
//! expression execution is possible through this interface.

use rmcp::{ErrorData as McpError, model::CallToolResult};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::core::NeovimMcpServer;

use std::path::Path;
use std::sync::Arc;

use super::breakpoint::{authorized_variable_names, denied_variable_name, file_authorized};
use super::recording::{CaptureScope, RecordingSession, denied, session_by_id};
use super::{envelope, tool_result};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StackAction {
    Frames,
    Scopes,
    Variables,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DebugStackRequest {
    /// Stack action: frames, scopes or variables
    pub action: StackAction,
    /// Capture session returned by debug_session start
    pub session_id: String,
    /// Hit identifier returned by a breakpoint hit event
    pub hit_id: String,
    /// Frozen frame identifier for scopes/variables
    pub frame_id: Option<String>,
    /// Scope reference returned by action=scopes
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    /// Opaque cursor from a previous frames/variables page
    pub cursor: Option<String>,
}

fn target_json(session: &RecordingSession) -> Value {
    json!({
        "session_id": session.id,
        "mcp_session_id": session.mcp_session_id,
        "handle_id": session.handle_id,
        "connection_id": session.connection.connection_id,
    })
}

fn parse_cursor(cursor: Option<&str>) -> Result<usize, McpError> {
    match cursor {
        None => Ok(0),
        Some(raw) => raw.parse::<usize>().map_err(|_| {
            denied(
                "invalid_cursor",
                "stack cursor is not a valid page offset",
                json!({ "cursor": raw }),
            )
        }),
    }
}

fn frame_file_authorized(session: &Arc<RecordingSession>, file: &str) -> bool {
    let path = Path::new(file);
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    file_authorized(session, path, &canonical)
}

fn sanitize_value(value: &mut Value) {
    let Some(kind) = value.get("kind").and_then(Value::as_str) else {
        return;
    };
    match kind {
        "table" => {
            let mut redacted = value
                .get("redacted_fields")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let entry_count = {
                let Some(entries) = value.get_mut("entries").and_then(Value::as_array_mut) else {
                    return;
                };
                entries.retain_mut(|entry| {
                    let denied = entry
                        .get("key")
                        .and_then(|key| key.get("kind"))
                        .and_then(Value::as_str)
                        == Some("string")
                        && entry
                            .get("key")
                            .and_then(|key| key.get("value"))
                            .and_then(Value::as_str)
                            .is_some_and(denied_variable_name);
                    if denied {
                        redacted += 1;
                        return false;
                    }
                    if let Some(value) = entry.get_mut("value") {
                        sanitize_value(value);
                    }
                    if let Some(key) = entry.get_mut("key") {
                        sanitize_value(key);
                    }
                    true
                });
                entries.len()
            };
            if let Some(map) = value.as_object_mut() {
                map.insert("entry_count".to_string(), json!(entry_count));
                if redacted > 0 {
                    map.insert("redacted_fields".to_string(), json!(redacted));
                }
            }
        }
        "function" => {
            let source = value
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !source.starts_with('@')
                && !source.starts_with("=[")
                && let Some(map) = value.as_object_mut()
            {
                map.insert("source".to_string(), json!("<chunk>"));
            }
        }
        _ => {}
    }
}

fn sanitize_hit(hit: &mut Value, session: &Arc<RecordingSession>) {
    let allowed_names = authorized_variable_names(session);
    let frame_count = {
        let Some(frames) = hit.get_mut("frames").and_then(Value::as_array_mut) else {
            return;
        };
        for frame in frames.iter_mut() {
            let file = frame
                .get("file")
                .and_then(Value::as_str)
                .map(str::to_string);
            let authorized = file
                .as_deref()
                .is_some_and(|file| frame_file_authorized(session, file));
            if let Some(map) = frame.as_object_mut() {
                let source = map
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !source.starts_with('@') && source != "=[C]" {
                    map.insert("source".to_string(), json!("<chunk>"));
                }
                if !authorized && !map.contains_key("restricted_reason") {
                    let reason = if file.is_none() {
                        "dynamic_or_unknown_source"
                    } else {
                        "frame_outside_authorized_scope"
                    };
                    map.insert("restricted_reason".to_string(), json!(reason));
                }
            }
            let Some(scopes) = frame.get_mut("scopes").and_then(Value::as_object_mut) else {
                continue;
            };
            for scope in scopes.values_mut() {
                let Some(items) = scope.get_mut("items").and_then(Value::as_array_mut) else {
                    if let Some(map) = scope.as_object_mut() {
                        map.insert("count".to_string(), json!(0));
                    }
                    continue;
                };
                if !authorized {
                    items.clear();
                } else {
                    items.retain_mut(|item| {
                        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                        if name.is_empty()
                            || denied_variable_name(name)
                            || !allowed_names.iter().any(|allowed| allowed == name)
                        {
                            return false;
                        }
                        if let Some(value) = item.get_mut("value") {
                            sanitize_value(value);
                        }
                        true
                    });
                }
                let count = items.len();
                if let Some(map) = scope.as_object_mut() {
                    map.insert("count".to_string(), json!(count));
                }
            }
        }
        frames.len()
    };
    if let Some(map) = hit.as_object_mut() {
        map.insert("frame_count".to_string(), json!(frame_count));
    }
}

fn frame_summary(frame: &Value, hit_id: &str) -> Value {
    let scopes = frame.get("scopes").and_then(Value::as_object);
    let scope_refs: Vec<Value> = scopes
        .map(|object| {
            object
                .values()
                .map(|scope| {
                    json!({
                        "ref": scope.get("scope_id"),
                        "name": scope.get("name"),
                        "count": scope.get("count"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "hit_id": hit_id,
        "frame_id": frame.get("frame_id"),
        "index": frame.get("index"),
        "name": frame.get("name"),
        "namewhat": frame.get("namewhat"),
        "what": frame.get("what"),
        "source": frame.get("source"),
        "file": frame.get("file"),
        "linedefined": frame.get("linedefined"),
        "line": frame.get("currentline"),
        "restricted_reason": frame.get("restricted_reason"),
        "scopes": scope_refs,
    })
}

pub async fn handle_debug_stack(
    server: &NeovimMcpServer,
    request: DebugStackRequest,
) -> Result<CallToolResult, McpError> {
    let session = session_by_id(server, &request.session_id)?;
    if !session.scopes.contains(&CaptureScope::Variables) {
        return Err(denied(
            "scope_denied",
            "stack snapshots require the variables capture scope",
            json!({ "session_id": session.id, "required_scope": "variables" }),
        ));
    }
    super::recording::prepare_stack_read(server, &session).await?;
    let offset = parse_cursor(request.cursor.as_deref())?;
    let mut hit = session.fetch_hit(&request.hit_id).await?;
    sanitize_hit(&mut hit, &session);
    let frames = hit
        .get("frames")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    match request.action {
        StackAction::Frames => {
            const PAGE: usize = 16;
            let start = offset.min(frames.len());
            let end = (start + PAGE).min(frames.len());
            let summaries: Vec<Value> = frames[start..end]
                .iter()
                .map(|frame| frame_summary(frame, &request.hit_id))
                .collect();
            let next_cursor = (end < frames.len()).then(|| end.to_string());
            let total = frames.len();
            tool_result(envelope(
                target_json(&session),
                json!({
                    "hit_id": request.hit_id,
                    "breakpoint_id": hit.get("breakpoint_id"),
                    "file": hit.get("file"),
                    "line": hit.get("line"),
                    "hit_count": hit.get("hit_count"),
                    "max_hits": hit.get("max_hits"),
                    "captured_at_ms": hit.get("captured_at_ms"),
                    "frames": summaries,
                    "frame_count": total,
                    "next_cursor": next_cursor,
                    "truncated": hit.get("truncated").cloned().unwrap_or(json!(false)),
                    "reasons": hit.get("reasons").cloned().unwrap_or(json!([])),
                    "limits": hit.get("limits"),
                }),
                Vec::new(),
                Some(json!({
                    "returned": summaries.len(),
                    "total": total,
                    "next_cursor": next_cursor,
                })),
            ))
        }
        StackAction::Scopes => {
            let frame_id = request.frame_id.ok_or_else(|| {
                denied(
                    "invalid_params",
                    "frame_id is required for action=scopes",
                    json!({ "session_id": session.id, "hit_id": request.hit_id }),
                )
            })?;
            let frame = frames
                .iter()
                .find(|frame| {
                    frame.get("frame_id").and_then(Value::as_str) == Some(frame_id.as_str())
                })
                .ok_or_else(|| {
                    denied(
                        "invalid_frame",
                        "frame_id does not belong to this hit",
                        json!({
                            "session_id": session.id,
                            "hit_id": request.hit_id,
                            "frame_id": frame_id,
                        }),
                    )
                })?;
            let scopes = frame.get("scopes").and_then(Value::as_object);
            let mut list: Vec<Value> = scopes
                .map(|object| {
                    object
                        .values()
                        .map(|scope| {
                            let name = scope.get("name").cloned().unwrap_or(json!("locals"));
                            let scope_id = scope.get("scope_id").cloned().unwrap_or(Value::Null);
                            json!({
                                "ref": scope_id,
                                "name": name,
                                "count": scope.get("count").cloned().unwrap_or(json!(0)),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            tool_result(envelope(
                target_json(&session),
                json!({
                    "hit_id": request.hit_id,
                    "frame_id": frame_id,
                    "scopes": list,
                }),
                Vec::new(),
                None,
            ))
        }
        StackAction::Variables => {
            const PAGE: usize = 64;
            let frame_id = request.frame_id.ok_or_else(|| {
                denied(
                    "invalid_params",
                    "frame_id is required for action=variables",
                    json!({ "session_id": session.id, "hit_id": request.hit_id }),
                )
            })?;
            let reference = request.reference.ok_or_else(|| {
                denied(
                    "invalid_params",
                    "ref is required for action=variables",
                    json!({ "session_id": session.id, "hit_id": request.hit_id }),
                )
            })?;
            let expected_prefix = format!("{}:", frame_id);
            if !reference.starts_with(&expected_prefix) {
                return Err(denied(
                    "invalid_ref",
                    "scope reference belongs to a different hit or frame",
                    json!({
                        "session_id": session.id,
                        "hit_id": request.hit_id,
                        "frame_id": frame_id,
                        "ref": reference,
                    }),
                ));
            }
            let scope_name = reference
                .strip_prefix(&expected_prefix)
                .unwrap_or_default()
                .to_string();
            if scope_name != "locals" && scope_name != "upvalues" {
                return Err(denied(
                    "invalid_ref",
                    "scope reference must name locals or upvalues",
                    json!({
                        "session_id": session.id,
                        "hit_id": request.hit_id,
                        "frame_id": frame_id,
                        "ref": reference,
                    }),
                ));
            }
            let frame = frames
                .iter()
                .find(|frame| {
                    frame.get("frame_id").and_then(Value::as_str) == Some(frame_id.as_str())
                })
                .ok_or_else(|| {
                    denied(
                        "invalid_frame",
                        "frame_id does not belong to this hit",
                        json!({
                            "session_id": session.id,
                            "hit_id": request.hit_id,
                            "frame_id": frame_id,
                        }),
                    )
                })?;
            let scope = frame
                .get("scopes")
                .and_then(|scopes| scopes.get(&scope_name))
                .ok_or_else(|| {
                    denied(
                        "invalid_ref",
                        "scope reference was not found on this frozen frame",
                        json!({
                            "session_id": session.id,
                            "hit_id": request.hit_id,
                            "frame_id": frame_id,
                            "ref": reference,
                        }),
                    )
                })?;
            let allowed_names = authorized_variable_names(&session);
            let raw_items = scope
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let filtered: Vec<Value> = raw_items
                .into_iter()
                .filter(|item| {
                    item.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| {
                            !denied_variable_name(name)
                                && allowed_names.iter().any(|allowed| allowed == name)
                        })
                })
                .collect();
            let total = filtered.len();
            let start = offset.min(total);
            let end = (start + PAGE).min(total);
            let items = filtered[start..end].to_vec();
            let next_cursor = (end < total).then(|| end.to_string());
            tool_result(envelope(
                target_json(&session),
                json!({
                    "hit_id": request.hit_id,
                    "frame_id": frame_id,
                    "ref": reference,
                    "scope": scope_name,
                    "variables": items,
                    "count": items.len(),
                    "total_matching": total,
                    "next_cursor": next_cursor,
                    "truncated": scope.get("truncated").cloned().unwrap_or(json!(false)),
                    "reasons": hit.get("reasons").cloned().unwrap_or(json!([])),
                    "limits": hit.get("limits"),
                }),
                Vec::new(),
                Some(json!({
                    "returned": items.len(),
                    "total": total,
                    "next_cursor": next_cursor,
                })),
            ))
        }
    }
}
