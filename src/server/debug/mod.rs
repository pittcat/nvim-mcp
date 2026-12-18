//! Neovim configuration and plugin diagnostics.
//!
//! Every entry point in this module answers with the same evidence envelope
//! (KTD2): target, collection time, data, warnings and paging information.
//! Records carry a `source` label (`observed`, `inferred` or `unknown`) and the
//! API or script that produced them. Lua probes project the fields they need;
//! Rust then bounds the encoded size.

pub mod artifacts;
pub mod bisect;
pub mod breakpoint;
pub mod health;
pub mod live;
pub mod profile;
pub mod recording;
pub mod recovery;
pub mod replay;
pub mod sandbox;
pub mod session;
pub mod snapshot;
pub mod source;
pub mod stack;
pub mod terminal;
pub mod tests;
pub mod timeline;
pub mod tools;

#[cfg(all(test, unix))]
mod experiment_tests;
#[cfg(all(test, unix))]
mod integration_tests;
#[cfg(all(test, unix))]
mod test_support;

use std::time::Duration;

use rmcp::{ErrorData as McpError, model::CallToolResult};
use rmpv::Value as NvimValue;
use serde_json::{Value, json};

use crate::{
    neovim::{NeovimClientTrait, NeovimError},
    server::lua_tools::convert_nvim_value_to_json,
};

/// Default number of records per page.
pub const DEFAULT_PAGE_SIZE: usize = 50;
/// Upper bound for records per page.
pub const MAX_PAGE_SIZE: usize = 200;
/// Upper bound for the encoded records of one response.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Default wait for a read-only probe against a live instance.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

pub const LUA_ENVIRONMENT: &str = include_str!("../lua/debug/environment.lua");
pub const LUA_CONFIG: &str = include_str!("../lua/debug/config.lua");
pub const LUA_RUNTIME: &str = concat!(
    include_str!("../lua/debug/lazy.lua"),
    include_str!("../lua/debug/runtime.lua")
);
pub const LUA_TRACE: &str = include_str!("../lua/debug/trace.lua");
pub const LUA_LANGUAGE: &str = include_str!("../lua/debug/language.lua");
pub const LUA_HIGHLIGHTS: &str = include_str!("../lua/debug/highlights.lua");
pub const LUA_PROFILE: &str = include_str!("../lua/debug/profile.lua");
pub const LUA_RELOAD: &str = include_str!("../lua/debug/reload.lua");
pub const LUA_OBSERVE: &str = include_str!("../lua/debug/observe.lua");
pub const LUA_MINI_RUNNER: &str = include_str!("../lua/debug/mini_runner.lua");

/// Clamp a requested page size into the supported range.
pub fn page_size(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE)
}

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn encoded_len(value: &Value) -> usize {
    serde_json::to_vec(value).map(|v| v.len()).unwrap_or(0)
}

pub(crate) fn truncate_string(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[truncated {} bytes]", &s[..end], s.len() - end)
}

/// Shorten every long string and long array inside `value`.
fn shorten(value: &Value, max_string: usize) -> Value {
    match value {
        Value::String(s) if s.len() > max_string => Value::String(truncate_string(s, max_string)),
        Value::Array(items) => {
            let mut out: Vec<Value> = items
                .iter()
                .take(DEFAULT_PAGE_SIZE)
                .map(|item| shorten(item, max_string))
                .collect();
            if items.len() > DEFAULT_PAGE_SIZE {
                out.push(json!({
                    "_truncated_items": items.len() - DEFAULT_PAGE_SIZE
                }));
            }
            Value::Array(out)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), shorten(v, max_string)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Shrink a JSON value so its encoded size fits `budget`. Strings are cut on
/// UTF-8 boundaries; arrays and objects drop whole items and record how many
/// were dropped.
fn truncate_to_budget(value: &Value, budget: usize) -> Value {
    if encoded_len(value) <= budget {
        return value.clone();
    }
    if budget == 0 {
        return json!({"_truncated": true, "_bytes": encoded_len(value)});
    }
    match value {
        Value::String(s) => {
            let keep = budget.saturating_sub(64).max(1);
            Value::String(truncate_string(s, keep))
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            let mut used = 2usize;
            for item in items {
                if used + 32 >= budget {
                    break;
                }
                let clipped = truncate_to_budget(item, budget - used - 32);
                let size = encoded_len(&clipped) + 1;
                if used + size > budget {
                    break;
                }
                used += size;
                out.push(clipped);
            }
            if out.len() < items.len() {
                out.push(json!({ "_truncated_items": items.len() - out.len() }));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            let mut used = 2usize;
            for (key, item) in map {
                let key_size = encoded_len(&Value::String(key.clone())) + 2;
                if used + key_size + 32 >= budget {
                    break;
                }
                let clipped = truncate_to_budget(item, budget - used - key_size - 32);
                let size = key_size + encoded_len(&clipped) + 1;
                if used + size > budget {
                    continue;
                }
                used += size;
                out.insert(key.clone(), clipped);
            }
            if out.len() < map.len() {
                out.insert(
                    "_truncated_fields".to_string(),
                    json!(map.len() - out.len()),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Make sure the complete encoded envelope, including warnings and outer
/// fields, stays within [`MAX_RESPONSE_BYTES`].
pub fn fit_envelope(mut envelope: Value) -> Value {
    let original = encoded_len(&envelope);
    if original <= MAX_RESPONSE_BYTES {
        return envelope;
    }
    let mut marker = format!(
        "response was {original} bytes; data was shortened to fit {MAX_RESPONSE_BYTES} bytes"
    );
    if let Some(object) = envelope.as_object_mut()
        && let Some(Value::Array(warnings)) = object.get_mut("warnings")
    {
        for warning in warnings.iter_mut() {
            if let Value::String(text) = warning {
                *text = truncate_string(text, 512);
            }
        }
        warnings.push(Value::String(marker.clone()));
    }
    let data = envelope.get("data").cloned().unwrap_or(Value::Null);
    let fixed = {
        let mut probe = envelope.clone();
        if let Some(object) = probe.as_object_mut() {
            object.insert("data".to_string(), Value::Null);
        }
        encoded_len(&probe)
    };
    let budget = MAX_RESPONSE_BYTES.saturating_sub(fixed).saturating_sub(128);
    let mut fitted = truncate_to_budget(&data, budget);
    if encoded_len(&fitted) > budget {
        fitted = json!({ "_truncated": true, "_bytes": encoded_len(&data) });
    }
    if let Some(object) = envelope.as_object_mut() {
        object.insert("data".to_string(), fitted);
    }
    if encoded_len(&envelope) > MAX_RESPONSE_BYTES {
        marker = format!(
            "response was {original} bytes; data was replaced to fit {MAX_RESPONSE_BYTES} bytes"
        );
        if let Some(object) = envelope.as_object_mut() {
            object.insert(
                "data".to_string(),
                json!({ "_truncated": true, "_bytes": encoded_len(&data) }),
            );
            if let Some(Value::Array(warnings)) = object.get_mut("warnings") {
                warnings.push(Value::String(marker));
            }
        }
    }
    envelope
}

/// Result of bounding a record list.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundedPage {
    pub records: Vec<Value>,
    pub next_cursor: Option<usize>,
    pub truncated_record: bool,
}

impl BoundedPage {
    pub fn page_info(&self, cursor: usize, limit: usize, total: usize) -> Value {
        json!({
            "cursor": cursor,
            "limit": limit,
            "returned": self.records.len(),
            "total": total,
            "next_cursor": self.next_cursor,
            "truncated_record": self.truncated_record,
        })
    }
}

/// Take at most `limit` records starting at `cursor`, keeping the encoded
/// records within [`MAX_RESPONSE_BYTES`].
///
/// Records are dropped whole. When a single record does not fit on its own it
/// is shortened in place and the cursor advances past it.
pub fn bound_records(records: &[Value], cursor: usize, limit: usize) -> BoundedPage {
    let limit = page_size(Some(limit));
    let start = cursor.min(records.len());
    let mut out = Vec::new();
    let mut used = 0usize;
    let mut next_cursor = None;
    let mut truncated_record = false;

    for (offset, record) in records[start..].iter().enumerate() {
        if out.len() >= limit {
            next_cursor = Some(start + offset);
            break;
        }
        let size = encoded_len(record);
        if used + size > MAX_RESPONSE_BYTES {
            if out.is_empty() {
                let mut max_string = 4096usize;
                let mut short = shorten(record, max_string);
                while encoded_len(&short) > MAX_RESPONSE_BYTES && max_string > 16 {
                    max_string /= 2;
                    short = shorten(record, max_string);
                }
                if encoded_len(&short) > MAX_RESPONSE_BYTES {
                    short = json!({
                        "_truncated": true,
                        "_bytes": size,
                    });
                }
                out.push(short);
                truncated_record = true;
                next_cursor = Some(start + offset + 1);
                break;
            }
            next_cursor = Some(start + offset);
            break;
        }
        out.push(record.clone());
        used += size;
    }

    BoundedPage {
        records: out,
        next_cursor: next_cursor.filter(|next| *next < records.len()),
        truncated_record,
    }
}

/// Build the evidence envelope returned by every debug entry point.
pub fn envelope(target: Value, data: Value, warnings: Vec<String>, page: Option<Value>) -> Value {
    json!({
        "target": target,
        "collected_at": now_rfc3339(),
        "data": data,
        "warnings": warnings,
        "page": page,
    })
}

/// Envelope for a list of records. Records are dropped whole until the
/// complete encoded envelope (outer fields, warnings and paging included)
/// fits [`MAX_RESPONSE_BYTES`].
pub fn paged_envelope(
    target: Value,
    key: &str,
    records: &[Value],
    cursor: usize,
    limit: usize,
    warnings: Vec<String>,
    extra: Value,
) -> Value {
    let limit = page_size(Some(limit));
    let start = cursor.min(records.len());
    let mut page = bound_records(records, start, limit);
    loop {
        let mut page_warnings = warnings.clone();
        if page.truncated_record {
            page_warnings.push(format!(
                "a record exceeded {MAX_RESPONSE_BYTES} bytes and was shortened"
            ));
        }
        if page.next_cursor.is_some() {
            page_warnings
                .push("more records are available; continue with page.next_cursor".to_string());
        }
        let mut data = extra.clone();
        if let Some(object) = data.as_object_mut() {
            object.insert(key.to_string(), Value::Array(page.records.clone()));
        }
        let built = envelope(
            target.clone(),
            data,
            page_warnings,
            Some(page.page_info(cursor, limit, records.len())),
        );
        if encoded_len(&built) <= MAX_RESPONSE_BYTES {
            return built;
        }
        if page.records.len() > 1 {
            page.records.pop();
            let next = start + page.records.len();
            page.next_cursor = (next < records.len()).then_some(next);
            continue;
        }
        return fit_envelope(built);
    }
}

pub fn target_value(connection_id: &str, target: Option<&str>) -> Value {
    json!({
        "connection_id": connection_id,
        "target": target,
    })
}

/// Error returned by a probe for an invalid request.
pub fn probe_error(error: &Value) -> Option<McpError> {
    let message = error.get("message")?.as_str()?;
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("invalid_params");
    Some(McpError::invalid_params(
        message.to_string(),
        Some(json!({ "error_type": code })),
    ))
}

/// Run a read-only Lua probe and convert its answer to JSON.
///
/// The probe receives one RPC argument: the JSON encoded `params`, available
/// in Lua as `...`. It returns `{ data = ..., warnings = ... }` or
/// `{ error = { code = ..., message = ... } }`.
pub async fn run_probe(
    client: &dyn NeovimClientTrait,
    lua: &str,
    params: &Value,
    timeout: Duration,
) -> Result<(Value, Vec<String>), McpError> {
    let encoded = serde_json::to_string(params).map_err(|e| {
        McpError::internal_error(format!("Failed to encode probe params: {e}"), None)
    })?;
    let raw = client
        .execute_lua_bounded(lua, vec![NvimValue::from(encoded)], timeout)
        .await
        .map_err(McpError::from)?;
    let result = convert_nvim_value_to_json(raw)
        .map_err(|e| McpError::from(NeovimError::Conversion(e.to_string())))?;

    if let Some(error) = result.get("error") {
        return Err(probe_error(error).unwrap_or_else(|| {
            McpError::internal_error("probe reported an unreadable error".to_string(), None)
        }));
    }

    let data = result.get("data").cloned().unwrap_or(Value::Null);
    let warnings = result
        .get("warnings")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok((data, warnings))
}

/// Output schema shared by the debug tools that emit structured content.
/// Every response is the fitted evidence envelope object; `data` is
/// action-specific and documented by each tool description.
pub fn structured_output_schema() -> std::sync::Arc<serde_json::Map<String, Value>> {
    let schema = json!({
        "type": "object",
        "properties": {
            "target": { "type": "object" },
            "collected_at": { "type": "string" },
            "data": { "type": "object" },
            "warnings": {
                "type": "array",
                "items": { "type": "string" }
            },
            "page": { "type": ["object", "null"] }
        },
        "required": ["target", "collected_at", "data", "warnings", "page"],
        "additionalProperties": true
    });
    std::sync::Arc::new(schema.as_object().cloned().unwrap_or_default())
}

/// Turn an envelope into the MCP tool result, enforcing the response size
/// limit on every debug response.
pub fn tool_result(envelope: Value) -> Result<CallToolResult, McpError> {
    let envelope = fit_envelope(envelope);
    Ok(CallToolResult::success(vec![rmcp::model::Content::json(
        envelope,
    )?]))
}

#[cfg(test)]
mod envelope_tests {
    use super::*;

    #[test]
    fn test_page_size_is_clamped() {
        assert_eq!(page_size(None), DEFAULT_PAGE_SIZE);
        assert_eq!(page_size(Some(0)), 1);
        assert_eq!(page_size(Some(10)), 10);
        assert_eq!(page_size(Some(100_000)), MAX_PAGE_SIZE);
    }

    #[test]
    fn test_bound_records_pages_by_count() {
        let records: Vec<Value> = (0..5).map(|i| json!({ "seq": i })).collect();
        let page = bound_records(&records, 0, 2);
        assert_eq!(page.records.len(), 2);
        assert_eq!(page.next_cursor, Some(2));
        assert!(!page.truncated_record);

        let last = bound_records(&records, 4, 2);
        assert_eq!(last.records.len(), 1);
        assert_eq!(last.next_cursor, None);

        let past_end = bound_records(&records, 99, 2);
        assert!(past_end.records.is_empty());
        assert_eq!(past_end.next_cursor, None);
    }

    #[test]
    fn test_bound_records_drops_whole_records_over_budget() {
        let big = "x".repeat(MAX_RESPONSE_BYTES + 1024);
        let records = vec![json!({ "n": 1 }), json!({ "n": 2, "text": big })];
        let page = bound_records(&records, 0, 10);
        assert_eq!(page.records.len(), 1);
        assert_eq!(page.records[0]["n"], json!(1));
        assert_eq!(page.next_cursor, Some(1));
        assert!(!page.truncated_record);
    }

    #[test]
    fn test_bound_records_shortens_oversized_single_record_and_advances() {
        let big = "x".repeat(200 * 1024);
        let records = vec![json!({ "text": big }), json!({ "n": 2 })];
        let page = bound_records(&records, 0, 10);
        assert_eq!(page.records.len(), 1);
        assert!(page.truncated_record);
        assert_eq!(page.next_cursor, Some(1));
        let text = page.records[0]["text"].as_str().unwrap();
        assert!(text.contains("truncated"));
        assert!(encoded_len(&page.records[0]) <= MAX_RESPONSE_BYTES);

        let rest = bound_records(&records, page.next_cursor.unwrap(), 10);
        assert_eq!(rest.records, vec![json!({ "n": 2 })]);
    }

    #[test]
    fn test_shorten_keeps_utf8_boundaries() {
        let text = "中".repeat(100);
        let shortened = shorten(&json!({ "t": text }), 10);
        let t = shortened["t"].as_str().unwrap();
        assert!(t.starts_with("中中中"));
        assert!(t.contains("truncated"));
    }

    #[test]
    fn test_paged_envelope_reports_next_cursor() {
        let records: Vec<Value> = (0..3).map(|i| json!({ "seq": i })).collect();
        let env = paged_envelope(
            json!({}),
            "events",
            &records,
            0,
            2,
            Vec::new(),
            json!({ "trace_id": "t1" }),
        );
        assert_eq!(env["data"]["events"].as_array().unwrap().len(), 2);
        assert_eq!(env["data"]["trace_id"], json!("t1"));
        assert_eq!(env["page"]["next_cursor"], json!(2));
        assert_eq!(env["page"]["total"], json!(3));
        assert!(!env["warnings"].as_array().unwrap().is_empty());
        assert!(env["collected_at"].as_str().unwrap().ends_with('Z'));
    }
    #[test]
    fn test_paged_envelope_counts_outer_fields_and_truncated_warnings() {
        let records: Vec<Value> = (0..20)
            .map(|i| json!({ "seq": i, "text": "中".repeat(1200) }))
            .collect();
        let huge_warning = "警".repeat(20000);
        let env = paged_envelope(
            json!({ "connection_id": "c", "target": "t" }),
            "events",
            &records,
            0,
            50,
            vec![huge_warning],
            json!({ "note": "x".repeat(5000) }),
        );
        assert!(
            encoded_len(&env) <= MAX_RESPONSE_BYTES,
            "envelope was {} bytes",
            encoded_len(&env)
        );
        let returned = env["data"]["events"].as_array().unwrap().len();
        assert!(returned > 0 && returned < records.len());
        assert_eq!(env["page"]["next_cursor"], json!(returned));
    }

    #[test]
    fn test_fit_envelope_bounds_every_response_shape() {
        let env = envelope(
            json!({ "session_id": "s" }),
            json!({
                "sections": (0..100).map(|i| json!({
                    "section": format!("s{i}"),
                    "changed": [json!({ "key": "中".repeat(3000) })]
                })).collect::<Vec<_>>(),
            }),
            vec!["w".repeat(10000)],
            None,
        );
        let fitted = fit_envelope(env);
        assert!(
            encoded_len(&fitted) <= MAX_RESPONSE_BYTES,
            "envelope was {} bytes",
            encoded_len(&fitted)
        );
        let warnings = fitted["warnings"].as_array().unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap().contains("shortened"))
        );
    }
}
