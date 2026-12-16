use rmcp::{ErrorData as McpError, schemars};
use rmpv::Value;
use serde_json::{Value as JsonValue, json};

use crate::neovim::{DocumentExpectation, DocumentIdentifier, NavigateOptions, NeovimClientTrait};

const QUICKFIX_LUA: &str = include_str!("../neovim/lua/quickfix.lua");
const CONTEXT_LUA: &str = include_str!("../neovim/lua/context.lua");
const REVIEW_LUA: &str = include_str!("../neovim/lua/review.lua");

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ReviewMarksRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Action: list, next, prev, jump or clear (default list)
    #[serde(default)]
    pub action: Option<String>,
    /// Restrict to one review batch
    #[serde(default)]
    pub batch_id: Option<u64>,
    /// Restrict to one buffer
    #[serde(default)]
    pub buffer: Option<u64>,
    /// Mark ID for action jump
    #[serde(default)]
    pub mark_id: Option<u64>,
    /// Clear every batch when true (action clear)
    #[serde(default)]
    pub all: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct GetContextRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Buffer to snapshot; defaults to the current buffer
    #[serde(default)]
    pub buffer: Option<u64>,
    /// Optional context observed earlier; verified in the same target-side call
    #[serde(default)]
    pub expected: Option<DocumentExpectation>,
    /// Include a bounded live text excerpt (default false)
    #[serde(default)]
    pub include_text: Option<bool>,
    /// Maximum lines when text is included (default 80, maximum 400)
    #[serde(default)]
    pub max_lines: Option<u64>,
    /// Maximum UTF-8 bytes when text is included (default 16384, maximum 65536)
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct GetQuickfixRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Opaque cursor returned by a previous page
    #[serde(default)]
    pub cursor: Option<String>,
    /// Maximum items per page (default 50, maximum 200)
    #[serde(default)]
    pub limit: Option<u64>,
    /// Read a specific quickfix list ID instead of the current list
    #[serde(default)]
    pub list_id: Option<u64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct GetLocationListRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Window whose location list should be read; defaults to the current window
    #[serde(default)]
    pub window: Option<u64>,
    /// Opaque cursor returned by a previous page
    #[serde(default)]
    pub cursor: Option<String>,
    /// Maximum items per page (default 50, maximum 200)
    #[serde(default)]
    pub limit: Option<u64>,
    /// Read a specific location list ID instead of the current list
    #[serde(default)]
    pub list_id: Option<u64>,
}

/// Nested document location accepted by `publish_findings`.
#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct FindingDocument {
    /// Absolute or working-directory-relative path of the finding file
    #[serde(alias = "filename", alias = "file")]
    pub path: Option<String>,
    /// Zero-based line index
    #[serde(default)]
    pub line: Option<u64>,
    /// Zero-based UTF-8 byte column (on a character boundary)
    #[serde(default)]
    pub character: Option<u64>,
    /// Zero-based half-open end line
    #[serde(default)]
    pub end_line: Option<u64>,
    /// Zero-based half-open end UTF-8 byte column
    #[serde(default)]
    pub end_character: Option<u64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct FindingInput {
    /// Nested document location; flattened path/line fields are also accepted
    #[serde(default)]
    pub document: Option<FindingDocument>,
    /// Path of the finding file (flattened form)
    #[serde(default, alias = "filename", alias = "file")]
    pub path: Option<String>,
    /// Zero-based line index (flattened form)
    #[serde(default)]
    pub line: Option<u64>,
    /// Zero-based UTF-8 byte column (flattened form)
    #[serde(default)]
    pub character: Option<u64>,
    /// Zero-based half-open end line (flattened form)
    #[serde(default)]
    pub end_line: Option<u64>,
    /// Zero-based half-open end UTF-8 byte column (flattened form)
    #[serde(default)]
    pub end_character: Option<u64>,
    /// Finding message shown in the list
    #[serde(alias = "text")]
    pub message: String,
    /// Severity: E/W/I/N or error/warning/info/note
    #[serde(default)]
    pub severity: Option<String>,
    /// Optional context guard for the target document
    #[serde(default)]
    pub expected: Option<DocumentExpectation>,
    /// Optional native quickfix entry number
    #[serde(default)]
    pub nr: Option<i64>,
    /// Optional module name
    #[serde(default)]
    pub module: Option<String>,
    /// Optional user data preserved in the quickfix item
    #[serde(default)]
    pub user_data: Option<JsonValue>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PublishFindingsRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Findings to publish; the whole batch is validated before committing
    #[serde(alias = "items")]
    pub findings: Vec<FindingInput>,
    /// Target list: `quickfix` (default) or `location`
    #[serde(default, alias = "list_type")]
    pub target: Option<String>,
    /// Window for a location list; defaults to the current window
    #[serde(default)]
    pub window: Option<u64>,
    /// List title
    #[serde(default)]
    pub title: Option<String>,
    /// Source recorded in the list context; defaults to `nvim-mcp`
    #[serde(default)]
    pub source: Option<String>,
    /// Also create review marks for loaded finding buffers (default false)
    #[serde(default, alias = "marks")]
    pub review_marks: Option<bool>,
}

fn serialize_params(params: JsonValue) -> Result<Value, McpError> {
    let text = serde_json::to_string(&params)
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    Ok(Value::from(text))
}

pub async fn run_quickfix_lua(
    client: &dyn NeovimClientTrait,
    params: JsonValue,
) -> Result<JsonValue, McpError> {
    let result = client
        .execute_lua_with_args(QUICKFIX_LUA, vec![serialize_params(params)?])
        .await?;
    let raw = result.as_str().ok_or_else(|| {
        McpError::internal_error("Invalid quickfix result format".to_string(), None)
    })?;
    let envelope: JsonValue = serde_json::from_str(raw).map_err(|error| {
        McpError::internal_error(format!("Failed to parse quickfix result: {error}"), None)
    })?;
    if envelope.get("ok").and_then(JsonValue::as_bool) == Some(true) {
        return Ok(envelope.get("result").cloned().unwrap_or(JsonValue::Null));
    }
    let error = envelope.get("error").cloned().unwrap_or(JsonValue::Null);
    let code = error
        .get("code")
        .and_then(JsonValue::as_str)
        .unwrap_or("internal_error");
    let message = error
        .get("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("quickfix operation failed");
    let observed = error.get("observed").cloned().unwrap_or(JsonValue::Null);
    let message_owned = message.to_string();
    match code {
        "invalid_window" => Err(McpError::invalid_params(
            message_owned,
            Some(json!({ "error_type": "invalid_window", "observed": observed })),
        )),
        "list_changed" => Err(McpError::invalid_request(
            message_owned,
            Some(json!({
                "error_type": "list_changed",
                "suggested_action": "restart",
                "observed": observed,
            })),
        )),
        "window_changed" => Err(McpError::invalid_request(
            message_owned,
            Some(json!({ "error_type": "window_changed", "observed": observed })),
        )),
        "list_not_found" => Err(McpError::invalid_params(
            message_owned,
            Some(json!({ "error_type": "list_not_found", "observed": observed })),
        )),
        "invalid_finding" => {
            if message_owned.starts_with("context_changed:") {
                Err(McpError::invalid_request(
                    format!(
                        "The selected document changed before findings were published ({message_owned}); re-read it and choose again"
                    ),
                    Some(json!({
                        "error_type": "context_changed",
                        "suggested_action": "re-read",
                        "observed": observed,
                    })),
                ))
            } else {
                Err(McpError::invalid_params(
                    message_owned,
                    Some(json!({
                        "error_type": "invalid_finding",
                        "observed": observed,
                    })),
                ))
            }
        }
        "invalid_params" => Err(McpError::invalid_params(
            message_owned,
            Some(json!({ "error_type": "invalid_params" })),
        )),
        _ => Err(McpError::internal_error(
            message_owned,
            Some(json!({ "error_type": code, "observed": observed })),
        )),
    }
}

pub async fn run_review_lua(
    client: &dyn NeovimClientTrait,
    params: JsonValue,
) -> Result<JsonValue, McpError> {
    let result = client
        .execute_lua_with_args(REVIEW_LUA, vec![serialize_params(params)?])
        .await?;
    let raw = result.as_str().ok_or_else(|| {
        McpError::internal_error("Invalid review result format".to_string(), None)
    })?;
    let envelope: JsonValue = serde_json::from_str(raw).map_err(|error| {
        McpError::internal_error(format!("Failed to parse review result: {error}"), None)
    })?;
    if envelope.get("ok").and_then(JsonValue::as_bool) == Some(true) {
        return Ok(envelope.get("result").cloned().unwrap_or(JsonValue::Null));
    }
    let error = envelope.get("error").cloned().unwrap_or(JsonValue::Null);
    let code = error
        .get("code")
        .and_then(JsonValue::as_str)
        .unwrap_or("internal_error");
    let message = error
        .get("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("review operation failed");
    if code == "invalid_params" {
        Err(McpError::invalid_params(
            message.to_string(),
            Some(json!({ "error_type": "invalid_params" })),
        ))
    } else {
        Err(McpError::internal_error(
            message.to_string(),
            Some(json!({ "error_type": code })),
        ))
    }
}

pub async fn review_marks(
    client: &dyn NeovimClientTrait,
    request: ReviewMarksRequest,
) -> Result<JsonValue, McpError> {
    let action = request.action.unwrap_or_else(|| "list".to_string());
    let mut params = serde_json::Map::new();
    match action.as_str() {
        "list" => {
            params.insert("op".to_string(), json!("list"));
        }
        "next" | "prev" => {
            params.insert("op".to_string(), json!("target"));
            params.insert("action".to_string(), json!(action));
        }
        "jump" => {
            params.insert("op".to_string(), json!("target"));
            params.insert("action".to_string(), json!("jump"));
            if let Some(mark_id) = request.mark_id {
                params.insert("mark_id".to_string(), json!(mark_id));
            } else {
                return Err(McpError::invalid_params(
                    "review_marks jump requires mark_id",
                    Some(json!({ "error_type": "invalid_params" })),
                ));
            }
        }
        "clear" => {
            params.insert("op".to_string(), json!("clear"));
            if let Some(all) = request.all {
                params.insert("all".to_string(), json!(all));
            }
        }
        other => {
            return Err(McpError::invalid_params(
                format!(
                    "unknown review_marks action '{other}'; use list, next, prev, jump or clear"
                ),
                Some(json!({ "error_type": "invalid_params" })),
            ));
        }
    }
    if let Some(batch_id) = request.batch_id {
        params.insert("batch_id".to_string(), json!(batch_id));
    }
    if let Some(buffer) = request.buffer {
        params.insert("buffer".to_string(), json!(buffer));
    }
    let mut result = run_review_lua(client, JsonValue::Object(params)).await?;
    if matches!(action.as_str(), "next" | "prev" | "jump") {
        let target = result.get("target").cloned().unwrap_or(JsonValue::Null);
        if target.is_null() {
            result["status"] = json!(
                result
                    .get("status")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("no_marks")
            );
            result["jumped"] = json!(false);
        } else {
            let buffer = target
                .get("buffer_id")
                .and_then(JsonValue::as_u64)
                .ok_or_else(|| {
                    McpError::internal_error("review target lacks buffer_id".to_string(), None)
                })?;
            let line = target.get("line").and_then(JsonValue::as_u64).unwrap_or(0);
            let character = target
                .get("character")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let navigation = client
                .navigate_with_options(
                    DocumentIdentifier::BufferId(buffer),
                    crate::neovim::Position { line, character },
                    None,
                    NavigateOptions {
                        mode: Some("show".to_string()),
                        force_split: false,
                        center: true,
                    },
                )
                .await?;
            result["navigation"] = serde_json::to_value(navigation)
                .map_err(|error| McpError::internal_error(error.to_string(), None))?;
            result["jumped"] = json!(true);
            result["status"] = json!("jumped");
        }
    }
    Ok(result)
}

pub async fn run_context_lua(
    client: &dyn NeovimClientTrait,
    params: JsonValue,
) -> Result<JsonValue, McpError> {
    let result = client
        .execute_lua_with_args(CONTEXT_LUA, vec![serialize_params(params)?])
        .await?;
    let raw = result.as_str().ok_or_else(|| {
        McpError::internal_error("Invalid context result format".to_string(), None)
    })?;
    let envelope: JsonValue = serde_json::from_str(raw).map_err(|error| {
        McpError::internal_error(format!("Failed to parse context result: {error}"), None)
    })?;
    if envelope.get("ok").and_then(JsonValue::as_bool) == Some(true) {
        return Ok(envelope.get("result").cloned().unwrap_or(JsonValue::Null));
    }
    let error = envelope.get("error").cloned().unwrap_or(JsonValue::Null);
    let code = error
        .get("code")
        .and_then(JsonValue::as_str)
        .unwrap_or("internal_error");
    let message = error
        .get("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("context snapshot failed");
    let observed = error.get("observed").cloned().unwrap_or(JsonValue::Null);
    match code {
        "context_changed" => Err(McpError::invalid_request(
            format!(
                "The context changed before the snapshot was taken ({message}); re-read it and choose again"
            ),
            Some(json!({
                "error_type": "context_changed",
                "suggested_action": "re-read",
                "observed": observed,
            })),
        )),
        "invalid_buffer" | "invalid_params" => Err(McpError::invalid_params(
            message.to_string(),
            Some(json!({ "error_type": code })),
        )),
        _ => Err(McpError::internal_error(
            message.to_string(),
            Some(json!({ "error_type": code, "observed": observed })),
        )),
    }
}

pub async fn get_context(
    client: &dyn NeovimClientTrait,
    request: GetContextRequest,
) -> Result<JsonValue, McpError> {
    let mut params = serde_json::Map::new();
    if let Some(buffer) = request.buffer {
        params.insert("buffer".to_string(), json!(buffer));
    }
    if let Some(expected) = request.expected {
        params.insert(
            "expected".to_string(),
            serde_json::to_value(expected)
                .map_err(|error| McpError::internal_error(error.to_string(), None))?,
        );
    }
    if let Some(include_text) = request.include_text {
        params.insert("include_text".to_string(), json!(include_text));
    }
    if let Some(max_lines) = request.max_lines {
        params.insert("max_lines".to_string(), json!(max_lines));
    }
    if let Some(max_bytes) = request.max_bytes {
        params.insert("max_bytes".to_string(), json!(max_bytes));
    }
    run_context_lua(client, JsonValue::Object(params)).await
}

pub async fn get_quickfix(
    client: &dyn NeovimClientTrait,
    request: GetQuickfixRequest,
) -> Result<JsonValue, McpError> {
    let mut params = json!({
        "op": "get",
        "list_type": "quickfix",
    });
    if let Some(cursor) = request.cursor {
        params["cursor"] = json!(cursor);
    }
    if let Some(limit) = request.limit {
        params["limit"] = json!(limit);
    }
    if let Some(list_id) = request.list_id {
        params["list_id"] = json!(list_id);
    }
    run_quickfix_lua(client, params).await
}

pub async fn get_location_list(
    client: &dyn NeovimClientTrait,
    request: GetLocationListRequest,
) -> Result<JsonValue, McpError> {
    let mut params = json!({
        "op": "get",
        "list_type": "location",
    });
    if let Some(window) = request.window {
        params["window"] = json!(window);
    }
    if let Some(cursor) = request.cursor {
        params["cursor"] = json!(cursor);
    }
    if let Some(limit) = request.limit {
        params["limit"] = json!(limit);
    }
    if let Some(list_id) = request.list_id {
        params["list_id"] = json!(list_id);
    }
    run_quickfix_lua(client, params).await
}

pub async fn publish_findings(
    client: &dyn NeovimClientTrait,
    request: PublishFindingsRequest,
) -> Result<JsonValue, McpError> {
    let review_enabled = request.review_marks == Some(true);
    let mut review_findings: Vec<JsonValue> = Vec::new();
    let mut findings = Vec::with_capacity(request.findings.len());
    for finding in request.findings {
        let nested = finding.document.unwrap_or_default();
        let path = finding.path.or(nested.path);
        let line = finding.line.or(nested.line);
        let character = finding.character.or(nested.character);
        let end_line = finding.end_line.or(nested.end_line);
        let end_character = finding.end_character.or(nested.end_character);
        let mut document = serde_json::Map::new();
        if let Some(path) = path {
            document.insert("path".to_string(), json!(path));
        }
        if let Some(line) = line {
            document.insert("line".to_string(), json!(line));
        }
        if let Some(character) = character {
            document.insert("character".to_string(), json!(character));
        }
        if let Some(end_line) = end_line {
            document.insert("end_line".to_string(), json!(end_line));
        }
        if let Some(end_character) = end_character {
            document.insert("end_character".to_string(), json!(end_character));
        }
        let document = JsonValue::Object(document);
        let message = finding.message;
        let severity = finding.severity;
        if review_enabled {
            let mut review = document.as_object().cloned().unwrap_or_default();
            review.insert("message".to_string(), json!(message));
            if let Some(severity) = &severity {
                review.insert("severity".to_string(), json!(severity));
            }
            review_findings.push(JsonValue::Object(review));
        }
        let mut entry = json!({
            "document": document,
            "message": message,
        });
        if let Some(severity) = severity {
            entry["severity"] = json!(severity);
        }
        if let Some(expected) = finding.expected {
            entry["expected"] = serde_json::to_value(expected)
                .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        }
        if let Some(nr) = finding.nr {
            entry["nr"] = json!(nr);
        }
        if let Some(module) = finding.module {
            entry["module"] = json!(module);
        }
        if let Some(user_data) = finding.user_data {
            entry["user_data"] = user_data;
        }
        findings.push(entry);
    }
    let mut params = json!({
        "op": "publish",
        "findings": findings,
    });
    if let Some(target) = request.target {
        params["target"] = json!(target);
    }
    if let Some(window) = request.window {
        params["window"] = json!(window);
    }
    if let Some(title) = request.title {
        params["title"] = json!(title);
    }
    if let Some(source) = request.source {
        params["source"] = json!(source);
    }
    let mut result = run_quickfix_lua(client, params).await?;
    if review_enabled {
        let review_params = json!({
            "op": "publish",
            "findings": review_findings,
            "source": "findings",
        });
        match run_review_lua(client, review_params).await {
            Ok(review) => {
                if let Some(batch_id) = review.get("batch_id") {
                    result["review_batch_id"] = batch_id.clone();
                }
                result["review_marks"] = review;
            }
            Err(error) => {
                result["review_marks"] = json!({
                    "error": error.to_string(),
                    "status": "error",
                });
            }
        }
    }
    Ok(result)
}
