//! Read-only theme and color inspection for Neovim instances.
//!
//! Each query is one bounded Lua probe pinned to a connection generation and
//! an explicit position. Results are evidence envelopes; colors keep their
//! source (`observed`, `inferred` or `unknown`) and basis, and unknown colors
//! never invent a HEX value. Large palette results are paged by complete
//! records and continuations are bound to the query parameters, connection
//! generation and canonical definition digest.

use rmcp::ErrorData as McpError;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::core::NeovimMcpServer;
use super::debug::{DEFAULT_PROBE_TIMEOUT, MAX_RESPONSE_BYTES, envelope, run_probe, target_value};

pub const LUA_THEME: &str = include_str!("lua/theme.lua");

/// Maximum highlight names accepted by one batch query.
pub const MAX_HIGHLIGHT_NAMES: usize = 256;
/// Default entries per theme page.
pub const DEFAULT_THEME_PAGE_SIZE: usize = 50;
/// Maximum entries per theme page.
pub const MAX_THEME_PAGE_SIZE: usize = 200;
/// Text budget reused from bounded frame paging (KTD4).
pub const THEME_TEXT_BUDGET: usize = crate::neovim::ui::history::MAX_TEXT_BYTES;
const MAX_PALETTE_RECORD_BYTES: usize = 24 * 1024;
const PALETTE_SPLIT_PIECE_BYTES: usize = 20 * 1024;

/// Request for a connection-scoped theme query without extra parameters.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ThemeCursorRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
}

/// Batch highlight lookup by group name.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ThemeHighlightRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Highlight group names to resolve (maximum 256)
    pub names: Vec<String>,
}

/// Enumerate the current global highlight table grouped by color.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ThemePaletteRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Opaque continuation cursor returned by a previous page
    pub cursor: Option<String>,
    /// Entries per page (default 50, maximum 200)
    pub limit: Option<usize>,
}

fn invalid_params(message: impl Into<String>, data: Value) -> McpError {
    McpError::invalid_params(message.into(), Some(data))
}

fn json_len(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

fn short_hash(parts: &[&str]) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\0");
    }
    hasher.finalize().to_hex().to_string()[..16].to_string()
}

struct Continuation {
    scope: &'static str,
    generation: u64,
    digest: String,
    params: String,
}

fn encode_continuation(binding: &Continuation, cursor: usize) -> String {
    let digest_tag = short_hash(&[binding.digest.as_str()]);
    let params_tag = short_hash(&[binding.params.as_str()]);
    let cursor_text = cursor.to_string();
    let generation_text = binding.generation.to_string();
    let mac = short_hash(&[
        binding.scope,
        &cursor_text,
        &generation_text,
        binding.digest.as_str(),
        binding.params.as_str(),
    ]);
    format!("{cursor_text}:{generation_text}:{digest_tag}:{params_tag}:{mac}")
}

fn stale_continuation(reason: &str, message: String) -> McpError {
    invalid_params(
        message,
        json!({
            "error_type": "continuation_invalidated",
            "reason": reason,
            "reread_required": true,
        }),
    )
}

fn decode_continuation(
    binding: &Continuation,
    token: &str,
    total: usize,
) -> Result<usize, McpError> {
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 5 {
        return Err(invalid_params(
            "continuation cursor is malformed; restart the query without a cursor",
            json!({
                "error_type": "invalid_continuation",
                "reread_required": true,
            }),
        ));
    }
    let cursor: usize = parts[0].parse().map_err(|_| {
        invalid_params(
            "continuation cursor position is invalid; restart the query",
            json!({
                "error_type": "invalid_continuation",
                "reread_required": true,
            }),
        )
    })?;
    let generation: u64 = parts[1].parse().map_err(|_| {
        invalid_params(
            "continuation cursor generation is invalid; restart the query",
            json!({
                "error_type": "invalid_continuation",
                "reread_required": true,
            }),
        )
    })?;
    if generation != binding.generation {
        return Err(stale_continuation(
            "connection_generation_changed",
            "continuation belongs to a different connection generation; re-read the first page"
                .to_string(),
        ));
    }
    let digest_tag = short_hash(&[binding.digest.as_str()]);
    let params_tag = short_hash(&[binding.params.as_str()]);
    if parts[2] != digest_tag {
        return Err(stale_continuation(
            "definitions_changed",
            "highlight definitions changed since the previous page; re-read from the first page"
                .to_string(),
        ));
    }
    if parts[3] != params_tag {
        return Err(stale_continuation(
            "query_parameters_changed",
            "query parameters changed since the previous page; re-read from the first page"
                .to_string(),
        ));
    }
    let cursor_text = cursor.to_string();
    let generation_text = generation.to_string();
    let expected = short_hash(&[
        binding.scope,
        &cursor_text,
        &generation_text,
        binding.digest.as_str(),
        binding.params.as_str(),
    ]);
    if parts[4] != expected {
        return Err(invalid_params(
            "continuation cursor failed validation; restart the query",
            json!({
                "error_type": "invalid_continuation",
                "reread_required": true,
            }),
        ));
    }
    if cursor > total {
        return Err(invalid_params(
            "continuation cursor points past the end of the result; restart the query",
            json!({
                "error_type": "invalid_continuation",
                "reread_required": true,
            }),
        ));
    }
    Ok(cursor)
}

fn connection_replaced(connection_id: &str) -> McpError {
    McpError::invalid_request(
        format!("connection '{connection_id}' was replaced while the theme query was running"),
        Some(json!({
            "error_type": "connection_replaced",
            "connection_id": connection_id,
            "suggested_action": "reconnect",
        })),
    )
}

fn ensure_generation(
    server: &NeovimMcpServer,
    connection_id: &str,
    generation: u64,
) -> Result<(), McpError> {
    if server.connection_generation(connection_id) == Some(generation) {
        Ok(())
    } else {
        Err(connection_replaced(connection_id))
    }
}

/// Inspect the active cursor in one read-only probe.
pub async fn inspect_cursor(
    server: &NeovimMcpServer,
    request: &ThemeCursorRequest,
) -> Result<Value, McpError> {
    let pinned = server.get_connection_pinned(&request.connection_id)?;
    let target = target_value(&request.connection_id, pinned.client.target().as_deref());
    let (data, warnings) = run_probe(
        pinned.client.as_ref(),
        LUA_THEME,
        &json!({ "op": "inspect_cursor" }),
        DEFAULT_PROBE_TIMEOUT,
    )
    .await?;
    ensure_generation(server, &request.connection_id, pinned.generation)?;
    Ok(envelope(target, data, warnings, None))
}

/// Resolve a batch of highlight group names without creating groups.
pub async fn get_highlight(
    server: &NeovimMcpServer,
    request: &ThemeHighlightRequest,
) -> Result<Value, McpError> {
    if request.names.len() > MAX_HIGHLIGHT_NAMES {
        return Err(invalid_params(
            format!("at most {MAX_HIGHLIGHT_NAMES} highlight names may be queried at once"),
            json!({
                "error_type": "invalid_params",
                "field": "names",
                "max": MAX_HIGHLIGHT_NAMES,
            }),
        ));
    }
    let pinned = server.get_connection_pinned(&request.connection_id)?;
    let target = target_value(&request.connection_id, pinned.client.target().as_deref());
    let (data, warnings) = run_probe(
        pinned.client.as_ref(),
        LUA_THEME,
        &json!({ "op": "get_highlight", "names": request.names }),
        DEFAULT_PROBE_TIMEOUT,
    )
    .await?;
    ensure_generation(server, &request.connection_id, pinned.generation)?;
    Ok(envelope(target, data, warnings, None))
}

fn empty_usages() -> Value {
    json!({
        "foreground": { "direct": [], "aliases": [] },
        "background": { "direct": [], "aliases": [] },
        "special": { "direct": [], "aliases": [] },
    })
}

fn record_too_large(detail: &str) -> McpError {
    McpError::internal_error(
        format!("a single palette record cannot fit the response budget: {detail}"),
        Some(json!({
            "error_type": "record_too_large",
            "limit_bytes": MAX_RESPONSE_BYTES,
        })),
    )
}

/// Split one oversized palette record along its reference lists. Derived
/// `direct_groups`/`linked_groups` summaries are dropped from split pieces
/// because every reference is still present in `usages`.
fn split_palette_record(entry: &Value) -> Result<Vec<Value>, McpError> {
    let Some(object) = entry.as_object() else {
        return Err(record_too_large("entry is not an object"));
    };
    let mut slots: Vec<(String, String, Value)> = Vec::new();
    if let Some(usages) = object.get("usages").and_then(Value::as_object) {
        for (role, usage) in usages {
            let Some(usage_object) = usage.as_object() else {
                continue;
            };
            for field in ["direct", "aliases"] {
                if let Some(items) = usage_object.get(field).and_then(Value::as_array) {
                    for item in items {
                        slots.push((role.clone(), field.to_string(), item.clone()));
                    }
                }
            }
        }
    }
    let mut skeleton = object.clone();
    skeleton.remove("direct_groups");
    skeleton.remove("linked_groups");
    skeleton.insert("usages".to_string(), empty_usages());
    let base = Value::Object(skeleton.clone());
    let mut pieces: Vec<Vec<(String, String, Value)>> = Vec::new();
    let mut current: Vec<(String, String, Value)> = Vec::new();
    let mut estimate = json_len(&base);

    let build = |refs: &[(String, String, Value)]| -> Value {
        let mut piece = Value::Object(skeleton.clone());
        if let Some(usages) = piece.get_mut("usages").and_then(Value::as_object_mut) {
            for (role, field, item) in refs {
                if let Some(usage) = usages.get_mut(role).and_then(Value::as_object_mut)
                    && let Some(items) = usage.get_mut(field).and_then(Value::as_array_mut)
                {
                    items.push(item.clone());
                }
            }
        }
        piece
    };

    if slots.is_empty() {
        // A large non-reference field (for example a long chain) can still be
        // split conservatively when it is an array.
        if let Some(chain) = object.get("chain").and_then(Value::as_array)
            && !chain.is_empty()
        {
            let mut chain_skeleton = object.clone();
            chain_skeleton.remove("chain");
            let chain_base = Value::Object(chain_skeleton);
            let mut parts: Vec<Vec<Value>> = Vec::new();
            let mut current_part: Vec<Value> = Vec::new();
            let mut chain_estimate = json_len(&chain_base);
            let chain_budget = PALETTE_SPLIT_PIECE_BYTES;
            for item in chain {
                let item_size = json_len(item) + 4;
                if chain_estimate + item_size > chain_budget && !current_part.is_empty() {
                    parts.push(std::mem::take(&mut current_part));
                    chain_estimate = json_len(&chain_base);
                }
                if chain_estimate + item_size > chain_budget {
                    return Err(record_too_large(
                        "a single link chain item exceeds the page budget",
                    ));
                }
                chain_estimate += item_size;
                current_part.push(item.clone());
            }
            if !current_part.is_empty() {
                parts.push(current_part);
            }
            let total = parts.len();
            let mut out = Vec::with_capacity(total);
            for (index, part) in parts.into_iter().enumerate() {
                let mut piece = chain_base.clone();
                if let Some(map) = piece.as_object_mut() {
                    map.insert("chain".to_string(), Value::Array(part));
                    map.insert(
                        "split".to_string(),
                        json!({ "part": index + 1, "parts": total, "field": "chain" }),
                    );
                }
                if json_len(&piece) > MAX_RESPONSE_BYTES {
                    return Err(record_too_large(
                        "a split chain piece exceeds the page budget",
                    ));
                }
                out.push(piece);
            }
            return Ok(out);
        }
        return Err(record_too_large("entry has no splittable reference list"));
    }

    for slot in slots {
        let slot_size = json_len(&slot.2) + 8;
        if estimate + slot_size > PALETTE_SPLIT_PIECE_BYTES && !current.is_empty() {
            pieces.push(std::mem::take(&mut current));
            estimate = json_len(&base);
        }
        if estimate + slot_size > PALETTE_SPLIT_PIECE_BYTES {
            return Err(record_too_large(
                "a single reference item exceeds the page budget",
            ));
        }
        estimate += slot_size;
        current.push(slot);
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    let total = pieces.len();
    let mut out = Vec::with_capacity(total);
    for (index, refs) in pieces.iter().enumerate() {
        let mut piece = build(refs);
        if let Some(map) = piece.as_object_mut() {
            map.insert(
                "split".to_string(),
                json!({ "part": index + 1, "parts": total, "field": "references" }),
            );
            map.insert("source".to_string(), json!("observed"));
            map.insert(
                "basis".to_string(),
                json!("references split across pages because one color record exceeded the page budget"),
            );
        }
        if json_len(&piece) > MAX_PALETTE_RECORD_BYTES {
            return Err(record_too_large(
                "a split palette piece exceeds the record budget",
            ));
        }
        out.push(piece);
    }
    Ok(out)
}

fn expand_palette_entries(raw: &[Value]) -> Result<(Vec<Value>, bool), McpError> {
    let mut entries = Vec::with_capacity(raw.len());
    let mut split = false;
    for entry in raw {
        if json_len(entry) <= MAX_PALETTE_RECORD_BYTES {
            entries.push(entry.clone());
            continue;
        }
        split = true;
        entries.extend(split_palette_record(entry)?);
    }
    Ok((entries, split))
}

fn palette_page_data(
    source: &Value,
    entries: Vec<Value>,
    total_entries: usize,
    digest: &str,
    token: Option<&str>,
) -> Value {
    let mut data = Map::new();
    data.insert("palette".to_string(), Value::Array(entries));
    data.insert(
        "scope".to_string(),
        source
            .get("scope")
            .cloned()
            .unwrap_or(json!("current global highlight table")),
    );
    data.insert("sort".to_string(), json!(["color", "usage", "group"]));
    data.insert(
        "counts".to_string(),
        json!({
            "groups": source.get("group_count").cloned().unwrap_or(json!(0)),
            "rgb_colors": source.get("color_count").cloned().unwrap_or(json!(0)),
            "cterm_indices": source.get("cterm_index_count").cloned().unwrap_or(json!(0)),
            "unresolved_links": source.get("unresolved_link_count").cloned().unwrap_or(json!(0)),
            "entries": total_entries,
        }),
    );
    data.insert(
        "uncolored_groups".to_string(),
        source.get("uncolored_groups").cloned().unwrap_or(json!([])),
    );
    data.insert(
        "default_colors".to_string(),
        source.get("default_colors").cloned().unwrap_or(Value::Null),
    );
    data.insert("definitions_digest".to_string(), json!(digest));
    data.insert(
        "next_cursor".to_string(),
        token.map_or(Value::Null, |v| json!(v)),
    );
    data.insert(
        "continuation".to_string(),
        json!({
            "next_cursor": token,
            "bound_to": "query parameters, connection generation and canonical definition digest",
            "reread_on_change": true,
        }),
    );
    data.insert("source".to_string(), json!("observed"));
    data.insert(
        "basis".to_string(),
        json!("nvim_get_hl(0, {}) global highlight table grouped by color, usage and group name"),
    );
    Value::Object(data)
}

/// Enumerate the current global highlight table, paged by complete records.
pub async fn get_palette(
    server: &NeovimMcpServer,
    request: &ThemePaletteRequest,
) -> Result<Value, McpError> {
    let limit = request
        .limit
        .unwrap_or(DEFAULT_THEME_PAGE_SIZE)
        .clamp(1, MAX_THEME_PAGE_SIZE);
    let pinned = server.get_connection_pinned(&request.connection_id)?;
    let target = target_value(&request.connection_id, pinned.client.target().as_deref());
    let (data, mut warnings) = run_probe(
        pinned.client.as_ref(),
        LUA_THEME,
        &json!({ "op": "get_palette" }),
        DEFAULT_PROBE_TIMEOUT,
    )
    .await?;
    ensure_generation(server, &request.connection_id, pinned.generation)?;
    let raw_entries = data
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let digest = data
        .get("digest")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if digest.is_empty() {
        return Err(McpError::internal_error(
            "palette probe did not return a definitions digest",
            Some(json!({ "error_type": "missing_digest" })),
        ));
    }
    let params_key = format!("scope=palette;limit={limit}");
    let binding = Continuation {
        scope: "palette",
        generation: pinned.generation,
        digest: digest.clone(),
        params: params_key,
    };
    let (entries, split) = expand_palette_entries(&raw_entries)?;
    if split {
        warnings.push(
            "oversized palette entries were split into reference-list pieces across pages"
                .to_string(),
        );
    }
    let start = if let Some(token) = &request.cursor {
        decode_continuation(&binding, token, entries.len())?
    } else {
        0
    };
    if start == entries.len() {
        let page_data = palette_page_data(&data, Vec::new(), entries.len(), &digest, None);
        let page = json!({
            "cursor": start,
            "limit": limit,
            "returned": 0,
            "total": entries.len(),
            "next_cursor": null,
            "truncated_record": false,
            "split_records": split,
        });
        return Ok(envelope(target, page_data, warnings, Some(page)));
    }

    let mut returned: Vec<Value> = Vec::new();
    let mut index = start;
    let budget = THEME_TEXT_BUDGET.min(MAX_RESPONSE_BYTES.saturating_sub(1024));
    while index < entries.len() && returned.len() < limit {
        returned.push(entries[index].clone());
        let next_index = index + 1;
        let trial_token =
            (next_index < entries.len()).then(|| encode_continuation(&binding, next_index));
        let mut trial_data = palette_page_data(
            &data,
            returned.clone(),
            entries.len(),
            &digest,
            trial_token.as_deref(),
        );
        if let Some(object) = trial_data.as_object_mut() {
            object.insert("split_records".to_string(), json!(split));
        }
        let page_info = json!({
            "cursor": start,
            "limit": limit,
            "returned": returned.len(),
            "total": entries.len(),
            "next_cursor": trial_token,
            "truncated_record": false,
            "split_records": split,
        });
        let trial = envelope(
            target.clone(),
            trial_data,
            warnings.clone(),
            Some(page_info),
        );
        if json_len(&trial) > budget {
            if returned.len() == 1 {
                return Err(record_too_large(
                    "the first palette record does not fit a response",
                ));
            }
            returned.pop();
            break;
        }
        index = next_index;
    }
    if returned.is_empty() && start < entries.len() {
        return Err(record_too_large(
            "no palette record fit the response budget",
        ));
    }
    let next_index = start + returned.len();
    let token = (next_index < entries.len()).then(|| encode_continuation(&binding, next_index));
    let mut page_data = palette_page_data(
        &data,
        returned.clone(),
        entries.len(),
        &digest,
        token.as_deref(),
    );
    if let Some(object) = page_data.as_object_mut() {
        object.insert("split_records".to_string(), json!(split));
    }
    let page = json!({
        "cursor": start,
        "limit": limit,
        "returned": returned.len(),
        "total": entries.len(),
        "next_cursor": token,
        "next_record": (next_index < entries.len()).then_some(next_index),
        "truncated_record": false,
        "split_records": split,
        "truncated": token.is_some(),
    });
    Ok(envelope(target, page_data, warnings, Some(page)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(digest: &str, params: &str, generation: u64) -> Continuation {
        Continuation {
            scope: "palette",
            generation,
            digest: digest.to_string(),
            params: params.to_string(),
        }
    }

    #[test]
    fn test_continuation_binds_digest_generation_and_params() {
        let base = binding("digest-a", "limit=5", 3);
        let token = encode_continuation(&base, 12);
        assert_eq!(decode_continuation(&base, &token, 20).unwrap(), 12);

        let changed_digest = binding("digest-b", "limit=5", 3);
        let err = decode_continuation(&changed_digest, &token, 20).unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap()["error_type"],
            "continuation_invalidated"
        );
        assert_eq!(err.data.as_ref().unwrap()["reason"], "definitions_changed");
        assert_eq!(err.data.as_ref().unwrap()["reread_required"], true);

        let changed_params = binding("digest-a", "limit=6", 3);
        let err = decode_continuation(&changed_params, &token, 20).unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap()["reason"],
            "query_parameters_changed"
        );

        let changed_generation = binding("digest-a", "limit=5", 4);
        let err = decode_continuation(&changed_generation, &token, 20).unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap()["reason"],
            "connection_generation_changed"
        );

        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == '0' { '1' } else { '0' });
        let err = decode_continuation(&base, &tampered, 20).unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap()["error_type"],
            "invalid_continuation"
        );

        let err = decode_continuation(&base, "not-a-token", 20).unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap()["error_type"],
            "invalid_continuation"
        );

        let err = decode_continuation(&base, &token, 4).unwrap_err();
        assert_eq!(
            err.data.as_ref().unwrap()["error_type"],
            "invalid_continuation"
        );
    }

    #[test]
    fn test_split_oversized_palette_record_preserves_every_reference() {
        let direct: Vec<Value> = (0..400)
            .map(|index| {
                json!({
                    "group": format!("ReferenceGroup{index:04}"),
                    "role": "foreground",
                    "styles": ["bold", "underline"],
                    "background_defined": true,
                })
            })
            .collect();
        let aliases: Vec<Value> = (0..100)
            .map(|index| {
                json!({
                    "group": format!("AliasGroup{index:04}"),
                    "target": "ReferenceGroup0000",
                    "via": "ReferenceGroup0000",
                    "chain": ["AliasGroup", "ReferenceGroup0000"],
                })
            })
            .collect();
        let record = json!({
            "kind": "rgb",
            "color": "#FF0000",
            "usages": {
                "foreground": { "direct": direct, "aliases": aliases },
                "background": { "direct": [], "aliases": [] },
                "special": { "direct": [], "aliases": [] },
            },
            "direct_groups": ["ReferenceGroup0000"],
            "linked_groups": aliases,
        });
        assert!(json_len(&record) > MAX_PALETTE_RECORD_BYTES);
        let pieces = split_palette_record(&record).unwrap();
        assert!(pieces.len() > 1);
        let mut direct_count = 0;
        let mut alias_count = 0;
        for (index, piece) in pieces.iter().enumerate() {
            assert!(json_len(piece) <= MAX_PALETTE_RECORD_BYTES, "{index}");
            assert_eq!(piece["split"]["part"], json!(index + 1));
            assert_eq!(piece["split"]["parts"], json!(pieces.len()));
            assert!(piece.get("direct_groups").is_none());
            assert!(piece.get("linked_groups").is_none());
            direct_count += piece["usages"]["foreground"]["direct"]
                .as_array()
                .unwrap()
                .len();
            alias_count += piece["usages"]["foreground"]["aliases"]
                .as_array()
                .unwrap()
                .len();
        }
        assert_eq!(direct_count, 400);
        assert_eq!(alias_count, 100);

        let huge = json!({
            "kind": "rgb",
            "color": "#00FF00",
            "usages": {
                "foreground": {
                    "direct": [{"group": "x".repeat(32 * 1024)}],
                    "aliases": []
                },
                "background": { "direct": [], "aliases": [] },
                "special": { "direct": [], "aliases": [] },
            },
        });
        let err = split_palette_record(&huge).unwrap_err();
        assert_eq!(err.data.as_ref().unwrap()["error_type"], "record_too_large");
    }
}

/// Zero-based buffer position: row and UTF-8 byte column.
#[derive(Debug, Clone, Copy, Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct BufferPosition {
    /// Zero-based line number
    pub row: u64,
    /// Zero-based UTF-8 byte column
    pub col: u64,
}

/// Inspect color distribution across a buffer range.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ThemeRegionRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Window showing the buffer to inspect
    pub window_id: u64,
    /// Left-closed start position in zero-based line and UTF-8 byte column
    pub start: BufferPosition,
    /// Right-open end position in zero-based line and UTF-8 byte column
    pub end: BufferPosition,
    /// Opaque continuation cursor returned by a previous page
    pub cursor: Option<String>,
    /// Maximum codepoints inspected on this page (default and maximum 512)
    pub limit: Option<usize>,
}

struct RegionToken {
    row: u64,
    col: u64,
    buffer_id: u64,
    changedtick: u64,
}

fn encode_region_token(
    generation: u64,
    buffer_id: u64,
    changedtick: u64,
    params: &str,
    row: u64,
    col: u64,
) -> String {
    let params_tag = short_hash(&[params]);
    let mac = short_hash(&[
        "region",
        &row.to_string(),
        &col.to_string(),
        &generation.to_string(),
        &buffer_id.to_string(),
        &changedtick.to_string(),
        params,
    ]);
    format!("{row}:{col}:{generation}:{buffer_id}:{changedtick}:{params_tag}:{mac}")
}

fn decode_region_token(
    token: &str,
    generation: u64,
    params: &str,
) -> Result<RegionToken, McpError> {
    let invalid = || {
        invalid_params(
            "region continuation cursor is malformed or failed validation; restart the query",
            json!({
                "error_type": "invalid_continuation",
                "reread_required": true,
            }),
        )
    };
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 7 {
        return Err(invalid());
    }
    let row: u64 = parts[0].parse().map_err(|_| invalid())?;
    let col: u64 = parts[1].parse().map_err(|_| invalid())?;
    let token_generation: u64 = parts[2].parse().map_err(|_| invalid())?;
    let buffer_id: u64 = parts[3].parse().map_err(|_| invalid())?;
    let changedtick: u64 = parts[4].parse().map_err(|_| invalid())?;
    if token_generation != generation {
        return Err(stale_continuation(
            "connection_generation_changed",
            "continuation belongs to a different connection generation; re-read the first page"
                .to_string(),
        ));
    }
    let params_tag = short_hash(&[params]);
    if parts[5] != params_tag {
        return Err(stale_continuation(
            "query_parameters_changed",
            "query parameters changed since the previous page; re-read from the first page"
                .to_string(),
        ));
    }
    let expected = short_hash(&[
        "region",
        &row.to_string(),
        &col.to_string(),
        &generation.to_string(),
        &buffer_id.to_string(),
        &changedtick.to_string(),
        params,
    ]);
    if parts[6] != expected {
        return Err(invalid());
    }
    Ok(RegionToken {
        row,
        col,
        buffer_id,
        changedtick,
    })
}

fn region_page_data(mut data: Value, token: Option<&str>) -> Value {
    let token_value = token.map_or(Value::Null, |value| json!(value));
    if let Some(object) = data.as_object_mut() {
        object.insert("next_cursor".to_string(), token_value.clone());
        object.insert(
            "continuation".to_string(),
            json!({
                "next_cursor": token_value,
                "bound_to": "query parameters, connection generation, window, buffer and changedtick",
                "reread_on_change": true,
            }),
        );
    }
    data
}

fn limit_region_ranges(mut envelope_value: Value, budget: usize) -> Value {
    if json_len(&envelope_value) <= budget {
        return envelope_value;
    }
    let total_ranges = envelope_value["data"]["ranges"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let mut returned = total_ranges;
    loop {
        if json_len(&envelope_value) <= budget || returned == 0 {
            break;
        }
        returned -= 1;
        if let Some(ranges) = envelope_value["data"]["ranges"].as_array_mut() {
            ranges.truncate(returned);
        }
        if let Some(data) = envelope_value["data"].as_object_mut() {
            data.insert(
                "ranges_truncated".to_string(),
                json!({ "returned": returned, "total": total_ranges }),
            );
        }
        if let Some(warnings) = envelope_value["warnings"].as_array_mut() {
            let note = "this page's ranges were truncated to fit the response budget; counts still cover the sampled page";
            if !warnings.iter().any(|item| item.as_str() == Some(note)) {
                warnings.push(json!(note));
            }
        }
    }
    if json_len(&envelope_value) > budget {
        crate::server::debug::fit_envelope(envelope_value)
    } else {
        envelope_value
    }
}

/// Inspect a buffer range page by page, counting codepoints per color.
pub async fn inspect_region(
    server: &NeovimMcpServer,
    request: &ThemeRegionRequest,
) -> Result<Value, McpError> {
    let limit = request.limit.unwrap_or(512).clamp(1, 512);
    let pinned = server.get_connection_pinned(&request.connection_id)?;
    let target = target_value(&request.connection_id, pinned.client.target().as_deref());
    let params_key = format!(
        "window_id={};start={}:{};end={}:{};limit={}",
        request.window_id,
        request.start.row,
        request.start.col,
        request.end.row,
        request.end.col,
        limit
    );
    let region_token = match &request.cursor {
        Some(token) => Some(decode_region_token(token, pinned.generation, &params_key)?),
        None => None,
    };
    let mut probe_params = json!({
        "op": "inspect_region",
        "window_id": request.window_id,
        "start": request.start,
        "end": request.end,
        "limit": limit,
    });
    if let Some(token) = &region_token {
        probe_params["resume"] = json!({ "row": token.row, "col": token.col });
        probe_params["expected"] = json!({
            "buffer_id": token.buffer_id,
            "changedtick": token.changedtick,
        });
    }
    let probe = run_probe(
        pinned.client.as_ref(),
        LUA_THEME,
        &probe_params,
        DEFAULT_PROBE_TIMEOUT,
    )
    .await;
    let (data, warnings) = match probe {
        Ok(answer) => answer,
        Err(error)
            if region_token.is_some()
                && error
                    .data
                    .as_ref()
                    .and_then(|data| data.get("error_type"))
                    .and_then(Value::as_str)
                    == Some("continuation_invalidated") =>
        {
            return Err(stale_continuation(
                "region_state_changed",
                "the window, buffer or text changed since the previous page; re-read from the first page"
                    .to_string(),
            ));
        }
        Err(error) => return Err(error),
    };
    ensure_generation(server, &request.connection_id, pinned.generation)?;
    let state = &data["state"];
    let buffer_id = state["buffer_id"].as_u64().unwrap_or(0);
    let changedtick = state["changedtick"].as_u64().unwrap_or(0);
    if let Some(token) = &region_token
        && (buffer_id != token.buffer_id || changedtick != token.changedtick)
    {
        return Err(stale_continuation(
            "region_state_changed",
            "the window, buffer or text changed since the previous page; re-read from the first page"
                .to_string(),
        ));
    }
    let next_position = data.get("next_position").cloned().unwrap_or(Value::Null);
    let next_token = if let (Some(row), Some(col)) = (
        next_position.get("row").and_then(Value::as_u64),
        next_position.get("col").and_then(Value::as_u64),
    ) {
        Some(encode_region_token(
            pinned.generation,
            buffer_id,
            changedtick,
            &params_key,
            row,
            col,
        ))
    } else {
        None
    };
    let complete = next_token.is_none();
    let sampled = data["sample"]["code_points"].as_u64().unwrap_or(0);
    let data = region_page_data(data, next_token.as_deref());
    let page = json!({
        "cursor": request.cursor,
        "limit": limit,
        "returned": sampled,
        "total": null,
        "next_cursor": next_token,
        "next_position": next_position,
        "complete": complete,
        "scope": "page",
        "truncated": !complete,
    });
    let mut envelope_value = envelope(target, data, warnings, Some(page));
    envelope_value["data"]["complete"] = json!(complete);
    let budget = THEME_TEXT_BUDGET.min(MAX_RESPONSE_BYTES.saturating_sub(1024));
    let envelope_value = limit_region_ranges(envelope_value, budget);
    Ok(envelope_value)
}

/// Zero-based display-cell rectangle for screen reads.
#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
pub struct ScreenRegionRequest {
    /// Zero-based display row
    pub row: i64,
    /// Zero-based display column
    pub col: i64,
    /// Width in display cells
    pub width: i64,
    /// Height in display rows
    pub height: i64,
}

/// Read a fixed persistent sandbox screen frame with per-cell attributes.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ThemeScreenRequest {
    /// Experiment identifier owned by the current MCP session
    pub experiment_id: String,
    /// Fixed frame identifier to read back; omit to read the current latest frame
    pub frame_id: Option<String>,
    /// Zero-based display-cell rectangle inside the frame; omit for the whole frame
    pub region: Option<ScreenRegionRequest>,
    /// Opaque continuation cursor returned by a previous page
    pub cursor: Option<String>,
    /// Lines per page (default 50, maximum 200)
    pub limit: Option<usize>,
}

const DEFAULT_SCREEN_PAGE_LINES: usize = 50;
const MAX_SCREEN_PAGE_LINES: usize = 200;

fn screen_unavailable() -> McpError {
    McpError::invalid_request(
        "experiment is not available in this session",
        Some(json!({
            "error_type": "experiment_unavailable",
        })),
    )
}

fn unsupported_color_screen(backend: &str, reason: &str) -> McpError {
    McpError::invalid_request(
        format!("color screen inspection is unavailable for backend '{backend}': {reason}"),
        Some(json!({
            "error_type": "unsupported_capability",
            "capability": "color_attributes",
            "backend": backend,
            "reason": reason,
        })),
    )
}

fn history_error_to_mcp(error: crate::neovim::ui::HistoryError) -> McpError {
    let message = error.message();
    McpError::invalid_request(message, Some(error.to_json()))
}

#[allow(clippy::result_large_err)]
fn color_screen_handle(
    server: &NeovimMcpServer,
    experiment_id: &str,
) -> Result<std::sync::Arc<super::debug::session::SandboxHandle>, McpError> {
    use super::debug::sandbox::UiBackend;
    use super::debug::session::SandboxStatus;

    let Some(handle) = server.debug_session.managed_sandbox(experiment_id) else {
        let Some(record) = server.debug_session.sandbox(experiment_id) else {
            if server.debug_session.is_closed_sandbox(experiment_id) {
                return Err(McpError::invalid_request(
                    format!("experiment '{experiment_id}' is closed and its frames are gone"),
                    Some(json!({
                        "error_type": "experiment_closed",
                        "status": "closed",
                    })),
                ));
            }
            return Err(screen_unavailable());
        };
        let backend = record.spec.ui_backend();
        if !backend.supports_color_attributes() {
            return Err(unsupported_color_screen(
                backend.as_str(),
                "the persistent UI backend is required for color screen inspection",
            ));
        }
        let (error_type, message) = match record.inner.try_lock() {
            Ok(inner) => {
                if inner.sandbox.is_none() || matches!(inner.status, SandboxStatus::Expired) {
                    (
                        "experiment_expired",
                        format!("experiment '{experiment_id}' has expired and its frames are gone"),
                    )
                } else {
                    (
                        "experiment_closed",
                        format!("experiment '{experiment_id}' is closed and its frames are gone"),
                    )
                }
            }
            Err(_) => (
                "experiment_closed",
                format!("experiment '{experiment_id}' is not available"),
            ),
        };
        let status = match record.inner.try_lock() {
            Ok(inner) => inner.status.as_str(),
            Err(_) => "unavailable",
        };
        return Err(McpError::invalid_request(
            message,
            Some(json!({ "error_type": error_type, "status": status })),
        ));
    };
    let backend = handle.spec.ui_backend();
    if !backend.supports_color_attributes() || backend != UiBackend::Persistent {
        return Err(unsupported_color_screen(
            backend.as_str(),
            "the persistent UI backend is required for color screen inspection",
        ));
    }
    Ok(handle)
}

struct ScreenToken {
    frame_id: String,
    offset: usize,
    frame_tag: String,
}

fn screen_frame_tag(frame_id: &str, seq: u64, generation: u64) -> String {
    short_hash(&[frame_id, &seq.to_string(), &generation.to_string()])
}

fn encode_screen_token(
    frame_id: &str,
    seq: u64,
    generation: u64,
    params_key: &str,
    offset: usize,
) -> String {
    let params_tag = short_hash(&[params_key]);
    let frame_tag = screen_frame_tag(frame_id, seq, generation);
    let mac = short_hash(&[
        "screen",
        frame_id,
        &offset.to_string(),
        &params_tag,
        &frame_tag,
    ]);
    format!("{frame_id}#{offset}#{params_tag}#{frame_tag}#{mac}")
}

fn decode_screen_token(token: &str, params_key: &str) -> Result<ScreenToken, McpError> {
    let invalid = || {
        invalid_params(
            "screen continuation cursor is malformed or failed validation; restart the query",
            json!({
                "error_type": "invalid_continuation",
                "reread_required": true,
            }),
        )
    };
    let parts: Vec<&str> = token.split('#').collect();
    if parts.len() != 5 {
        return Err(invalid());
    }
    let frame_id = parts[0].to_string();
    let offset: usize = parts[1].parse().map_err(|_| invalid())?;
    let params_tag = parts[2];
    let frame_tag = parts[3].to_string();
    if params_tag != short_hash(&[params_key]) {
        return Err(stale_continuation(
            "query_parameters_changed",
            "screen query parameters changed since the previous page; re-read from the first page"
                .to_string(),
        ));
    }
    let expected = short_hash(&[
        "screen",
        &frame_id,
        &offset.to_string(),
        params_tag,
        &frame_tag,
    ]);
    if parts[4] != expected {
        return Err(invalid());
    }
    Ok(ScreenToken {
        frame_id,
        offset,
        frame_tag,
    })
}

fn color_hex(value: Option<u32>) -> Value {
    value
        .map(|color| json!(format!("#{color:06X}")))
        .unwrap_or(Value::Null)
}

fn attr_style_names(attr: &crate::neovim::ui::grid::HighlightAttr) -> Vec<&'static str> {
    let mut styles = Vec::new();
    for (name, enabled) in [
        ("bold", attr.bold),
        ("italic", attr.italic),
        ("underline", attr.underline),
        ("undercurl", attr.undercurl),
        ("underdouble", attr.underdouble),
        ("underdotted", attr.underdotted),
        ("underdashed", attr.underdashed),
        ("strikethrough", attr.strikethrough),
        ("reverse", attr.reverse),
        ("standout", attr.standout),
        ("nocombine", attr.nocombine),
        ("blink", attr.blink),
        ("dim", attr.dim),
        ("altfont", attr.altfont),
    ] {
        if enabled {
            styles.push(name);
        }
    }
    styles
}

fn attr_field_display(value: Option<u32>, default_value: Option<u32>, role: &str) -> Value {
    if let Some(color) = value {
        json!({
            "color": format!("#{color:06X}"),
            "source": "observed",
            "basis": "frozen frame highlight attribute definition",
        })
    } else if let Some(color) = default_value {
        json!({
            "color": format!("#{color:06X}"),
            "source": "default",
            "basis": format!("default_colors_set {role}"),
        })
    } else {
        json!({
            "color": null,
            "source": "unknown",
            "basis": format!("attribute does not define {role} and no default color was observed"),
        })
    }
}

fn swapped_display(from: &Value) -> Value {
    json!({
        "color": from.get("color").cloned().unwrap_or(Value::Null),
        "source": from.get("source").cloned().unwrap_or(Value::Null),
        "basis": format!(
            "reverse applied to {}",
            from.get("basis").and_then(Value::as_str).unwrap_or("the other color field")
        ),
    })
}

fn screen_attribute_json(
    id: u64,
    attr: Option<&crate::neovim::ui::grid::HighlightAttr>,
    defaults: Option<crate::neovim::ui::grid::DefaultColors>,
) -> Value {
    let Some(attr) = attr else {
        return json!({
            "hl_id": id,
            "defined": false,
            "source": "unknown",
            "basis": "frozen frame attribute table",
            "reason": format!("highlight attribute id {id} has no definition in this frame"),
        });
    };
    let default_foreground = defaults.and_then(|value| value.foreground);
    let default_background = defaults.and_then(|value| value.background);
    let default_special = defaults.and_then(|value| value.special);
    let mut foreground = attr_field_display(attr.foreground, default_foreground, "foreground");
    let mut background = attr_field_display(attr.background, default_background, "background");
    let special = attr_field_display(attr.special, default_special, "special");
    if attr.reverse {
        let original_foreground = foreground.clone();
        let original_background = background.clone();
        foreground = swapped_display(&original_background);
        background = swapped_display(&original_foreground);
    }
    json!({
        "hl_id": id,
        "defined": true,
        "source": "observed",
        "basis": "highlight attribute definition frozen when the frame was flushed",
        "foreground": color_hex(attr.foreground),
        "background": color_hex(attr.background),
        "special": color_hex(attr.special),
        "cterm_foreground": attr.cterm_foreground,
        "cterm_background": attr.cterm_background,
        "styles": attr_style_names(attr),
        "reverse": attr.reverse,
        "blend": attr.blend,
        "url": attr.url.clone().map_or(Value::Null, Value::String),
        "display": {
            "foreground": foreground,
            "background": background,
            "special": special,
            "reverse_applied": attr.reverse,
            "source": "inferred",
            "basis": "resolved attribute fields with known default colors; reverse applied last",
        },
    })
}

fn default_colors_json(colors: Option<&crate::neovim::ui::grid::FrameColors>) -> Value {
    match colors.and_then(|frame| frame.default_colors) {
        Some(defaults) => json!({
            "foreground": color_hex(defaults.foreground),
            "background": color_hex(defaults.background),
            "special": color_hex(defaults.special),
            "cterm_foreground": defaults.cterm_foreground,
            "cterm_background": defaults.cterm_background,
            "source": "observed",
            "basis": "default_colors_set frozen at frame flush",
        }),
        None => json!({
            "foreground": null,
            "background": null,
            "special": null,
            "cterm_foreground": null,
            "cterm_background": null,
            "source": "unknown",
            "basis": "default_colors_set was not observed before this frame was flushed",
        }),
    }
}

fn screen_runs_for_region(
    frame: &crate::neovim::ui::grid::Frame,
    region: crate::neovim::ui::grid::FrameRegion,
) -> Vec<Value> {
    let mut lines = Vec::with_capacity(region.height);
    for row in region.row..region.row + region.height {
        let mut runs = Vec::new();
        let mut col = region.col;
        let end_col = region.col + region.width;
        while col < end_col {
            let Some(first) = frame.cell_at(row, col) else {
                col += 1;
                continue;
            };
            let hl_id = first.hl_id;
            let start = col;
            let mut width = 0usize;
            let mut text = String::new();
            while col < end_col {
                let Some(cell) = frame.cell_at(row, col) else {
                    break;
                };
                if cell.hl_id != hl_id {
                    break;
                }
                if !cell.continuation {
                    text.push_str(&cell.text);
                }
                width += 1;
                col += 1;
            }
            runs.push(json!({
                "col": start,
                "width": width,
                "text": text,
                "hl_id": hl_id,
            }));
        }
        lines.push(json!({ "row": row, "runs": runs }));
    }
    lines
}

fn screen_attributes_for_lines(
    frame: &crate::neovim::ui::grid::Frame,
    lines: &[Value],
) -> (Value, Value) {
    use std::collections::BTreeSet;

    let mut ids = BTreeSet::new();
    for line in lines {
        if let Some(runs) = line.get("runs").and_then(Value::as_array) {
            for run in runs {
                if let Some(id) = run.get("hl_id").and_then(Value::as_u64) {
                    ids.insert(id);
                }
            }
        }
    }
    let colors = frame.colors.as_ref();
    let defaults = colors.and_then(|value| value.default_colors);
    let implicit_zero = crate::neovim::ui::grid::HighlightAttr::default();
    let mut attributes = Map::new();
    for id in &ids {
        let explicit = colors.and_then(|value| value.attributes.get(id));
        let selected = match explicit {
            Some(attr) => Some(attr),
            None if *id == 0 => Some(&implicit_zero),
            None => None,
        };
        let mut entry = screen_attribute_json(*id, selected, defaults);
        if *id == 0
            && explicit.is_none()
            && let Some(object) = entry.as_object_mut()
        {
            object.insert(
                "basis".to_string(),
                json!("implicit default attribute 0 (no explicit definition)"),
            );
        }
        attributes.insert(id.to_string(), entry);
    }
    let mut group_hints = Map::new();
    if let Some(colors) = colors {
        for (name, id) in &colors.group_to_attr {
            if ids.contains(id) {
                group_hints.insert(name.clone(), json!(id));
            }
        }
    }
    (Value::Object(attributes), Value::Object(group_hints))
}

#[allow(clippy::too_many_arguments)]
fn screen_page_data(
    experiment_id: &str,
    backend: &str,
    frame: &crate::neovim::ui::grid::Frame,
    region: crate::neovim::ui::grid::FrameRegion,
    page_lines: Vec<Value>,
    token: Option<&str>,
    total_lines: usize,
    offset: usize,
    limit: usize,
    returned_lines: usize,
) -> Value {
    let (attributes, group_hints) = screen_attributes_for_lines(frame, &page_lines);
    let defaults_json = default_colors_json(frame.colors.as_ref());
    let background_color = frame
        .colors
        .as_ref()
        .and_then(|colors| colors.default_colors)
        .and_then(|defaults| defaults.background)
        .map(|color| format!("#{color:06X}"))
        .map_or(Value::Null, Value::String);
    let background_source = if background_color.is_null() {
        "unknown"
    } else {
        "default_colors_set"
    };
    let cursor = if frame.cursor_available {
        json!({ "row": frame.cursor.row, "col": frame.cursor.col })
    } else {
        Value::Null
    };
    let color_table = frame.colors.as_ref().map(|colors| {
        json!({
            "complete": colors.complete,
            "missing_ids": colors.missing_ids,
            "reason": colors.reason,
        })
    });
    let token_value = token.map_or(Value::Null, |value| json!(value));
    json!({
        "experiment_id": experiment_id,
        "backend": backend,
        "frame_id": frame.frame_id,
        "seq": frame.seq,
        "generation": frame.generation,
        "source": frame.source,
        "basis": frame.basis,
        "frame_size": { "width": frame.width, "height": frame.height },
        "region": region.to_json(),
        "coordinate_system": "zero_based_display_cells_right_open",
        "cursor": cursor,
        "cursor_available": frame.cursor_available,
        "cursor_note": "grid cursor coordinates only; pixels under or around the cursor are not inferred",
        "columns_source": frame.columns_source,
        "mode": frame.mode,
        "grid_default_colors": defaults_json,
        "grid_background": {
            "color": background_color,
            "source": background_source,
            "basis": "grid background from frozen default_colors_set; per-cell backgrounds are in attributes",
        },
        "color_table": color_table,
        "attributes": attributes,
        "group_hints": group_hints,
        "lines": page_lines,
        "total_lines": total_lines,
        "next_cursor": token_value,
        "complete": token.is_none(),
        "page": {
            "frame_id": frame.frame_id,
            "cursor": offset,
            "limit": limit,
            "returned": returned_lines,
            "total": total_lines,
            "next_cursor": token,
            "next_line": (token.is_some()).then_some(offset + returned_lines),
            "complete": token.is_none(),
            "scope": "frame",
            "note": "pages always read this fixed frame reference",
        },
    })
}

/// Read a fixed frame from a persistent sandbox without touching its lease.
pub async fn get_screen(
    server: &NeovimMcpServer,
    request: &ThemeScreenRequest,
) -> Result<Value, McpError> {
    let limit = request
        .limit
        .unwrap_or(DEFAULT_SCREEN_PAGE_LINES)
        .clamp(1, MAX_SCREEN_PAGE_LINES);
    let handle = color_screen_handle(server, &request.experiment_id)?;
    let backend = handle.spec.ui_backend().as_str();
    let region_key = match &request.region {
        Some(region) => format!(
            "{},{},{},{}",
            region.row, region.col, region.width, region.height
        ),
        None => "full".to_string(),
    };
    let params_key = format!("region={region_key};limit={limit}");
    let decoded_token = match &request.cursor {
        Some(token) => Some(decode_screen_token(token, &params_key)?),
        None => None,
    };
    let frame = if let Some(token) = &decoded_token {
        if let Some(requested) = &request.frame_id
            && requested != &token.frame_id
        {
            return Err(stale_continuation(
                "frame_parameter_changed",
                "frame_id differs from the frame bound by the continuation cursor; re-read from the first page"
                    .to_string(),
            ));
        }
        handle
            .ui
            .get(&token.frame_id)
            .map_err(history_error_to_mcp)?
    } else if let Some(frame_id) = &request.frame_id {
        handle.ui.get(frame_id).map_err(history_error_to_mcp)?
    } else {
        handle.ui.latest().map_err(history_error_to_mcp)?
    };
    if let Some(token) = &decoded_token {
        let expected_tag = screen_frame_tag(&frame.frame_id, frame.seq, frame.generation);
        if expected_tag != token.frame_tag {
            return Err(stale_continuation(
                "frame_identity_changed",
                "the frame bound by the continuation cursor changed identity; re-read from the first page"
                    .to_string(),
            ));
        }
    }
    let Some(frame_colors) = frame.colors.as_ref() else {
        return Err(unsupported_color_screen(
            backend,
            "this frame carries no grid attribute table (terminal frames do not provide color data)",
        ));
    };
    let region = match &request.region {
        Some(region) => frame
            .validate_region(region.row, region.col, region.width, region.height)
            .map_err(|error| {
                McpError::invalid_params(
                    error.message().to_string(),
                    Some(json!({ "error_type": error.code() })),
                )
            })?,
        None => crate::neovim::ui::grid::FrameRegion {
            row: 0,
            col: 0,
            width: usize::from(frame.width),
            height: usize::from(frame.height),
        },
    };
    let all_lines = screen_runs_for_region(&frame, region);
    let total_lines = all_lines.len();
    let start = decoded_token
        .as_ref()
        .map(|token| token.offset)
        .unwrap_or(0);
    if start > total_lines {
        return Err(invalid_params(
            "screen continuation cursor points past the region",
            json!({ "error_type": "invalid_continuation", "reread_required": true }),
        ));
    }
    let target = json!({
        "experiment_id": request.experiment_id,
        "backend": backend,
        "frame_id": frame.frame_id,
    });
    let mut warnings: Vec<String> = frame_colors.warnings.clone();
    if !frame_colors.complete {
        warnings.push(format!(
            "frame color table is incomplete: {}",
            frame_colors
                .reason
                .clone()
                .unwrap_or_else(|| format!("missing attribute ids {:?}", frame_colors.missing_ids))
        ));
    }
    let mut page_lines: Vec<Value> = Vec::new();
    let mut index = start;
    let mut last_token: Option<String> = None;
    let budget = THEME_TEXT_BUDGET.min(MAX_RESPONSE_BYTES.saturating_sub(1024));
    while index < total_lines && page_lines.len() < limit {
        page_lines.push(all_lines[index].clone());
        let next_offset = index + 1;
        let token = (next_offset < total_lines).then(|| {
            encode_screen_token(
                &frame.frame_id,
                frame.seq,
                frame.generation,
                &params_key,
                next_offset,
            )
        });
        let page_data = screen_page_data(
            &request.experiment_id,
            backend,
            &frame,
            region,
            page_lines.clone(),
            token.as_deref(),
            total_lines,
            start,
            limit,
            page_lines.len(),
        );
        let page_info = page_data["page"].clone();
        let trial = envelope(target.clone(), page_data, warnings.clone(), Some(page_info));
        if json_len(&trial) > budget {
            if page_lines.len() == 1 {
                return Err(record_too_large(
                    "the first screen line does not fit the response budget",
                ));
            }
            page_lines.pop();
            break;
        }
        last_token = token;
        index = next_offset;
    }
    if page_lines.is_empty() && start < total_lines {
        return Err(record_too_large("no screen line fit the response budget"));
    }
    let next_offset = start + page_lines.len();
    let token = if next_offset < total_lines {
        last_token.or_else(|| {
            Some(encode_screen_token(
                &frame.frame_id,
                frame.seq,
                frame.generation,
                &params_key,
                next_offset,
            ))
        })
    } else {
        None
    };
    let page_data = screen_page_data(
        &request.experiment_id,
        backend,
        &frame,
        region,
        page_lines,
        token.as_deref(),
        total_lines,
        start,
        limit,
        next_offset.min(total_lines) - start,
    );
    let page = page_data["page"].clone();
    Ok(envelope(target, page_data, warnings, Some(page)))
}

/// Maximum explicit color pairs accepted by one contrast check.
pub const MAX_CONTRAST_PAIRS: usize = 128;
/// Default WCAG contrast threshold.
pub const DEFAULT_CONTRAST_THRESHOLD: f64 = 4.5;
/// Minimum accepted contrast threshold.
pub const MIN_CONTRAST_THRESHOLD: f64 = 1.0;
/// Maximum accepted contrast threshold.
pub const MAX_CONTRAST_THRESHOLD: f64 = 21.0;

/// One explicit foreground/background pair with optional source labels.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ContrastPairRequest {
    /// Optional caller identifier echoed in the result
    #[serde(default)]
    pub id: Option<Value>,
    /// Optional caller label echoed in the result
    #[serde(default, alias = "name")]
    pub label: Option<Value>,
    /// Foreground color as `#RRGGBB` or `{ color, source, basis }`
    #[serde(default, alias = "fg")]
    pub foreground: Option<Value>,
    /// Background color as `#RRGGBB` or `{ color, source, basis }`
    #[serde(default, alias = "bg")]
    pub background: Option<Value>,
    /// Optional highlight group or scenario name echoed for comparison
    #[serde(default)]
    pub group: Option<String>,
    /// Optional foreground group name echoed for comparison
    #[serde(default, alias = "fg_group")]
    pub foreground_group: Option<String>,
    /// Optional background group name echoed for comparison
    #[serde(default, alias = "bg_group")]
    pub background_group: Option<String>,
    /// Optional frame identifier echoed for comparison
    #[serde(default, alias = "frame")]
    pub frame_id: Option<String>,
    /// Optional fallback foreground source when no object source is supplied
    #[serde(default)]
    pub foreground_source: Option<String>,
    /// Optional fallback background source when no object source is supplied
    #[serde(default)]
    pub background_source: Option<String>,
}

/// Batch contrast-check request.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ThemeContrastRequest {
    /// Explicit sRGB foreground/background pairs (maximum 128)
    pub pairs: Vec<ContrastPairRequest>,
    /// Contrast threshold between 1 and 21 (default 4.5)
    #[serde(default)]
    pub threshold: Option<f64>,
}

/// WCAG 2.2 relative luminance for an sRGB 24-bit color.
pub fn relative_luminance(rgb: u32) -> f64 {
    fn linear(channel: u8) -> f64 {
        let srgb = f64::from(channel) / 255.0;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    }
    let red = linear(((rgb >> 16) & 0xFF) as u8);
    let green = linear(((rgb >> 8) & 0xFF) as u8);
    let blue = linear((rgb & 0xFF) as u8);
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

/// WCAG 2.2 contrast ratio between two sRGB colors using unrounded values.
pub fn contrast_ratio(first: u32, second: u32) -> f64 {
    let a = relative_luminance(first);
    let b = relative_luminance(second);
    let (lighter, darker) = if a >= b { (a, b) } else { (b, a) };
    (lighter + 0.05) / (darker + 0.05)
}

fn parse_hex_rgb(text: &str) -> Result<u32, String> {
    let trimmed = text.trim();
    if trimmed.len() != 7 || !trimmed.starts_with('#') {
        return Err(format!("invalid HEX color '{text}' (expected #RRGGBB)"));
    }
    let digits = &trimmed[1..];
    if !digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(format!("invalid HEX color '{text}' (expected #RRGGBB)"));
    }
    u32::from_str_radix(digits, 16).map_err(|_| format!("invalid HEX color '{text}'"))
}

fn normalized_hex(rgb: u32) -> String {
    format!("#{rgb:06X}")
}

struct ParsedColor {
    rgb: Option<u32>,
    source: String,
    basis: String,
    error_kind: Option<&'static str>,
    reason: Option<String>,
    original: Value,
}

fn is_transparent_token(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "" | "none" | "transparent" | "n/a" | "null")
}

fn parse_contrast_color(
    input: Option<&Value>,
    fallback_source: Option<&str>,
    role: &str,
) -> ParsedColor {
    let original = input.cloned().unwrap_or(Value::Null);
    let default_source = fallback_source
        .filter(|source| !source.trim().is_empty())
        .unwrap_or("observed")
        .to_string();
    let unknown = |reason: String, source: String, basis: String| ParsedColor {
        rgb: None,
        source,
        basis,
        error_kind: Some("unknown"),
        reason: Some(reason),
        original: original.clone(),
    };
    let invalid = |reason: String, source: String, basis: String| ParsedColor {
        rgb: None,
        source,
        basis,
        error_kind: Some("input_error"),
        reason: Some(reason),
        original: original.clone(),
    };
    let Some(value) = input else {
        return unknown(
            format!("{role} color is missing; an explicit HEX pair is required"),
            "unknown".to_string(),
            format!("no {role} color was supplied"),
        );
    };
    if value.is_null() {
        return unknown(
            format!("{role} color is missing; an explicit HEX pair is required"),
            "unknown".to_string(),
            format!("no {role} color was supplied"),
        );
    }
    match value {
        Value::String(text) => {
            if is_transparent_token(text) {
                return unknown(
                    format!("{role} color '{text}' is transparent or unset; no HEX is assumed"),
                    "unknown".to_string(),
                    format!("{role} input is transparent or unset"),
                );
            }
            match parse_hex_rgb(text) {
                Ok(rgb) => ParsedColor {
                    rgb: Some(rgb),
                    source: default_source,
                    basis: format!("explicit {role} sRGB HEX input"),
                    error_kind: None,
                    reason: None,
                    original: original.clone(),
                },
                Err(reason) => invalid(
                    reason,
                    default_source,
                    format!("{role} input failed HEX validation"),
                ),
            }
        }
        Value::Object(map) => {
            let source = map
                .get("source")
                .and_then(Value::as_str)
                .or(fallback_source)
                .filter(|source| !source.trim().is_empty())
                .unwrap_or("observed")
                .to_string();
            let basis = map
                .get("basis")
                .and_then(Value::as_str)
                .unwrap_or("explicit color input")
                .to_string();
            let color_value = map
                .get("color")
                .or_else(|| map.get("hex"))
                .or_else(|| map.get("value"));
            if source.eq_ignore_ascii_case("unknown") {
                let reason = map
                    .get("reason")
                    .and_then(Value::as_str)
                    .or_else(|| map.get("basis").and_then(Value::as_str))
                    .unwrap_or("input marks this color source as unknown")
                    .to_string();
                return unknown(reason, "unknown".to_string(), basis);
            }
            let Some(color_value) = color_value else {
                return unknown(
                    format!("{role} color object has no color field"),
                    source,
                    basis,
                );
            };
            if color_value.is_null() {
                return unknown(
                    format!("{role} color is null; an explicit HEX pair is required"),
                    source,
                    basis,
                );
            }
            let Some(text) = color_value.as_str() else {
                return invalid(
                    format!("{role} color must be a #RRGGBB string"),
                    source,
                    basis,
                );
            };
            if is_transparent_token(text) {
                return unknown(
                    format!("{role} color '{text}' is transparent or unset; no HEX is assumed"),
                    source,
                    basis,
                );
            }
            match parse_hex_rgb(text) {
                Ok(rgb) => ParsedColor {
                    rgb: Some(rgb),
                    source,
                    basis,
                    error_kind: None,
                    reason: None,
                    original: original.clone(),
                },
                Err(reason) => invalid(reason, source, basis),
            }
        }
        _ => invalid(
            format!("{role} color must be a #RRGGBB string or object with color/source"),
            default_source,
            format!("{role} input is not a color value"),
        ),
    }
}

fn parsed_color_json(color: &ParsedColor) -> Value {
    let mut object = Map::new();
    object.insert("input".to_string(), color.original.clone());
    object.insert(
        "color".to_string(),
        color
            .rgb
            .map_or(Value::Null, |rgb| json!(normalized_hex(rgb))),
    );
    object.insert("source".to_string(), json!(color.source));
    object.insert("basis".to_string(), json!(color.basis));
    if let Some(reason) = &color.reason {
        object.insert("reason".to_string(), json!(reason));
    }
    Value::Object(object)
}

/// Evaluate explicit sRGB foreground/background pairs against WCAG 2.2.
pub fn check_contrast(request: &ThemeContrastRequest) -> Result<Value, McpError> {
    if request.pairs.len() > MAX_CONTRAST_PAIRS {
        return Err(invalid_params(
            format!("at most {MAX_CONTRAST_PAIRS} contrast pairs may be checked in one batch"),
            json!({
                "error_type": "too_many_pairs",
                "max": MAX_CONTRAST_PAIRS,
                "count": request.pairs.len(),
            }),
        ));
    }
    let threshold = request.threshold.unwrap_or(DEFAULT_CONTRAST_THRESHOLD);
    if !threshold.is_finite()
        || !(MIN_CONTRAST_THRESHOLD..=MAX_CONTRAST_THRESHOLD).contains(&threshold)
    {
        return Err(invalid_params(
            format!(
                "contrast threshold must be between {MIN_CONTRAST_THRESHOLD} and {MAX_CONTRAST_THRESHOLD}; got {threshold}"
            ),
            json!({
                "error_type": "invalid_threshold",
                "threshold": threshold,
                "min": MIN_CONTRAST_THRESHOLD,
                "max": MAX_CONTRAST_THRESHOLD,
            }),
        ));
    }
    let mut results = Vec::with_capacity(request.pairs.len());
    let mut pass_count = 0usize;
    let mut fail_count = 0usize;
    let mut unknown_count = 0usize;
    let mut input_error_count = 0usize;
    for (index, pair) in request.pairs.iter().enumerate() {
        let foreground = parse_contrast_color(
            pair.foreground.as_ref(),
            pair.foreground_source.as_deref(),
            "foreground",
        );
        let background = parse_contrast_color(
            pair.background.as_ref(),
            pair.background_source.as_deref(),
            "background",
        );
        let mut object = Map::new();
        object.insert("index".to_string(), json!(index));
        if let Some(id) = &pair.id {
            object.insert("id".to_string(), id.clone());
        }
        if let Some(label) = &pair.label {
            object.insert("label".to_string(), label.clone());
        }
        if let Some(group) = &pair.group {
            object.insert("group".to_string(), json!(group));
        }
        if let Some(group) = &pair.foreground_group {
            object.insert("foreground_group".to_string(), json!(group));
        }
        if let Some(group) = &pair.background_group {
            object.insert("background_group".to_string(), json!(group));
        }
        if let Some(frame_id) = &pair.frame_id {
            object.insert("frame_id".to_string(), json!(frame_id));
        }
        object.insert("threshold".to_string(), json!(threshold));
        object.insert("foreground".to_string(), parsed_color_json(&foreground));
        object.insert("background".to_string(), parsed_color_json(&background));
        object.insert(
            "standard".to_string(),
            json!("WCAG 2.2 relative luminance and contrast ratio"),
        );
        let has_input_error = foreground.error_kind == Some("input_error")
            || background.error_kind == Some("input_error");
        if has_input_error {
            input_error_count += 1;
            object.insert("status".to_string(), json!("input_error"));
            object.insert("verdict".to_string(), json!("input_error"));
            object.insert("pass".to_string(), Value::Null);
            object.insert("ratio".to_string(), Value::Null);
            let reason = foreground
                .reason
                .clone()
                .or_else(|| background.reason.clone())
                .unwrap_or_else(|| "invalid color input".to_string());
            object.insert("reason".to_string(), json!(reason));
            object.insert(
                "basis".to_string(),
                json!("per-item HEX validation; the batch continues for other pairs"),
            );
        } else if let (Some(fg), Some(bg)) = (foreground.rgb, background.rgb) {
            let ratio = contrast_ratio(fg, bg);
            let passed = ratio + 1e-12 >= threshold;
            if passed {
                pass_count += 1;
            } else {
                fail_count += 1;
            }
            object.insert("ratio".to_string(), json!(ratio));
            object.insert(
                "status".to_string(),
                json!(if passed { "pass" } else { "fail" }),
            );
            object.insert(
                "verdict".to_string(),
                json!(if passed { "pass" } else { "fail" }),
            );
            object.insert("pass".to_string(), json!(passed));
            object.insert(
                "comparison".to_string(),
                json!(format!(
                    "ratio {} {} threshold {}",
                    ratio,
                    if passed { ">=" } else { "<" },
                    threshold
                )),
            );
            object.insert(
                "basis".to_string(),
                json!("WCAG 2.2 relative luminance and contrast ratio; comparison uses unrounded values"),
            );
        } else {
            unknown_count += 1;
            object.insert("status".to_string(), json!("unknown"));
            object.insert("verdict".to_string(), json!("unknown"));
            object.insert("pass".to_string(), Value::Null);
            object.insert("ratio".to_string(), Value::Null);
            let reason = foreground
                .reason
                .clone()
                .or_else(|| background.reason.clone())
                .unwrap_or_else(|| "foreground or background could not be determined".to_string());
            object.insert("reason".to_string(), json!(reason));
            object.insert(
                "basis".to_string(),
                json!("insufficient color evidence; no HEX is invented and no pass conclusion is given"),
            );
        }
        results.push(Value::Object(object));
    }
    let data = json!({
        "threshold": threshold,
        "standard": "WCAG 2.2 relative luminance and contrast ratio",
        "formula": {
            "relative_luminance": "linearize each sRGB channel (<=0.04045 -> c/12.92, else ((c+0.055)/1.055)^2.4), then 0.2126*R + 0.7152*G + 0.0722*B",
            "contrast_ratio": "(L_lighter + 0.05) / (L_darker + 0.05)",
            "comparison": "unrounded ratio >= threshold",
        },
        "threshold_range": { "min": MIN_CONTRAST_THRESHOLD, "max": MAX_CONTRAST_THRESHOLD },
        "max_pairs": MAX_CONTRAST_PAIRS,
        "scope_note": "only the supplied explicit sRGB pairs are evaluated; this does not claim theme-wide accessibility compliance",
        "pairs": results,
        "summary": {
            "total": request.pairs.len(),
            "pass": pass_count,
            "fail": fail_count,
            "unknown": unknown_count,
            "input_error": input_error_count,
        },
        "source": "computed",
        "basis": "WCAG 2.2 relative luminance and contrast ratio definitions",
    });
    Ok(envelope(
        json!({ "kind": "contrast" }),
        data,
        Vec::new(),
        None,
    ))
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    #[test]
    fn u6_wcag_luminance_and_contrast_formula() {
        assert!((relative_luminance(0x000000) - 0.0).abs() < 1e-12);
        assert!((relative_luminance(0xFFFFFF) - 1.0).abs() < 1e-12);
        assert!((contrast_ratio(0x000000, 0xFFFFFF) - 21.0).abs() < 1e-12);
        assert!((contrast_ratio(0xFFFFFF, 0x000000) - 21.0).abs() < 1e-12);
        assert!((contrast_ratio(0x123456, 0x123456) - 1.0).abs() < 1e-12);
        let grey_white = contrast_ratio(0x777777, 0xFFFFFF);
        assert!(
            (4.4..4.5).contains(&grey_white),
            "#777777 on white should fail 4.5, got {grey_white}"
        );
        assert!(
            (contrast_ratio(0x777777, 0xFFFFFF) - contrast_ratio(0xFFFFFF, 0x777777)).abs() < 1e-12
        );
    }

    fn pair(id: &str, fg: Value, bg: Value) -> ContrastPairRequest {
        ContrastPairRequest {
            id: Some(json!(id)),
            label: None,
            foreground: Some(fg),
            background: Some(bg),
            group: None,
            foreground_group: None,
            background_group: None,
            frame_id: None,
            foreground_source: None,
            background_source: None,
        }
    }

    #[test]
    fn u6_batch_preserves_ids_sources_and_per_item_errors() {
        let mut grey = pair("grey", json!("#777777"), json!("#FFFFFF"));
        grey.group = Some("Comment".to_string());
        grey.frame_id = Some("sess:exp:g1:f2".to_string());
        grey.label = Some(json!("before"));
        let mut ok_grey = pair("grey-at-threshold", json!("#777777"), json!("#FFFFFF"));
        let _ = &mut ok_grey;
        let request = ThemeContrastRequest {
            threshold: Some(4.5),
            pairs: vec![
                pair("black-white", json!("#000000"), json!("#FFFFFF")),
                grey,
                pair("bad-hex", json!("not-a-hex"), json!("#FFFFFF")),
                pair("transparent", json!("transparent"), json!("#FFFFFF")),
                pair(
                    "unknown-source",
                    json!({"color": "#000000", "source": "unknown", "reason": "not observed"}),
                    json!("#FFFFFF"),
                ),
                pair(
                    "inferred",
                    json!({"color": "#112233", "source": "inferred", "basis": "from frame"}),
                    json!("#ffffff"),
                ),
            ],
        };
        let envelope = check_contrast(&request).unwrap();
        assert_eq!(envelope["data"]["threshold"], json!(4.5));
        let results = envelope["data"]["pairs"].as_array().unwrap();
        assert_eq!(results.len(), 6);

        let black = &results[0];
        assert_eq!(black["id"], json!("black-white"));
        assert_eq!(black["status"], json!("pass"));
        assert_eq!(black["pass"], json!(true));
        assert!((black["ratio"].as_f64().unwrap() - 21.0).abs() < 1e-12);

        let grey = &results[1];
        assert_eq!(grey["id"], json!("grey"));
        assert_eq!(grey["group"], json!("Comment"));
        assert_eq!(grey["frame_id"], json!("sess:exp:g1:f2"));
        assert_eq!(grey["label"], json!("before"));
        assert_eq!(grey["status"], json!("fail"));
        assert_eq!(grey["pass"], json!(false));
        assert!(
            grey["basis"]
                .as_str()
                .unwrap_or_default()
                .contains("unrounded")
        );

        let bad = &results[2];
        assert_eq!(bad["id"], json!("bad-hex"));
        assert_eq!(bad["status"], json!("input_error"));
        assert_eq!(bad["pass"], Value::Null);
        assert_eq!(bad["ratio"], Value::Null);
        assert!(bad["reason"].as_str().unwrap_or_default().contains("HEX"));

        let transparent = &results[3];
        assert_eq!(transparent["status"], json!("unknown"));
        assert_eq!(transparent["pass"], Value::Null);
        assert_eq!(transparent["ratio"], Value::Null);
        assert!(
            transparent["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("transparent")
        );

        let unknown = &results[4];
        assert_eq!(unknown["status"], json!("unknown"));
        assert_eq!(unknown["foreground"]["color"], Value::Null);
        assert_eq!(unknown["foreground"]["source"], json!("unknown"));
        assert_eq!(unknown["reason"], json!("not observed"));

        let inferred = &results[5];
        assert_eq!(inferred["status"], json!("pass"));
        assert_eq!(inferred["foreground"]["color"], json!("#112233"));
        assert_eq!(inferred["foreground"]["source"], json!("inferred"));
        assert_eq!(inferred["background"]["color"], json!("#FFFFFF"));
        assert_eq!(inferred["background"]["source"], json!("observed"));

        let summary = &envelope["data"]["summary"];
        assert_eq!(summary["total"], json!(6));
        assert_eq!(summary["pass"], json!(2));
        assert_eq!(summary["fail"], json!(1));
        assert_eq!(summary["unknown"], json!(2));
        assert_eq!(summary["input_error"], json!(1));
        assert!(
            envelope["data"]["scope_note"]
                .as_str()
                .unwrap_or_default()
                .contains("does not claim theme-wide")
        );
    }

    #[test]
    fn u6_threshold_boundary_and_batch_validation() {
        let grey_white = contrast_ratio(0x777777, 0xFFFFFF);
        let at_threshold = ThemeContrastRequest {
            threshold: Some(grey_white),
            pairs: vec![pair("grey", json!("#777777"), json!("#FFFFFF"))],
        };
        let result = check_contrast(&at_threshold).unwrap();
        assert_eq!(result["data"]["pairs"][0]["status"], json!("pass"));
        assert_eq!(result["data"]["pairs"][0]["pass"], json!(true));

        let below_four_five = ThemeContrastRequest {
            threshold: Some(4.5),
            pairs: vec![pair("grey", json!("#777777"), json!("#FFFFFF"))],
        };
        let result = check_contrast(&below_four_five).unwrap();
        assert_eq!(result["data"]["pairs"][0]["status"], json!("fail"));

        // Swapping foreground and background preserves the ratio.
        let a = contrast_ratio(0x112233, 0xFEDCBA);
        let b = contrast_ratio(0xFEDCBA, 0x112233);
        assert!((a - b).abs() < 1e-12);

        for bad_threshold in [0.5, 0.0, -1.0, 21.5, f64::NAN, f64::INFINITY] {
            let request = ThemeContrastRequest {
                threshold: Some(bad_threshold),
                pairs: vec![pair("black", json!("#000000"), json!("#FFFFFF"))],
            };
            let error = check_contrast(&request).unwrap_err();
            assert_eq!(
                error.data.as_ref().unwrap()["error_type"],
                json!("invalid_threshold"),
                "threshold {bad_threshold}"
            );
        }

        let too_many = ThemeContrastRequest {
            threshold: None,
            pairs: (0..=MAX_CONTRAST_PAIRS)
                .map(|index| pair(&format!("p{index}"), json!("#000000"), json!("#FFFFFF")))
                .collect(),
        };
        let error = check_contrast(&too_many).unwrap_err();
        assert_eq!(
            error.data.as_ref().unwrap()["error_type"],
            json!("too_many_pairs")
        );
        assert_eq!(error.data.as_ref().unwrap()["max"], json!(128));
    }
}
