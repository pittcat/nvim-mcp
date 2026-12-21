//! Read-only high-level diagnosis (`diagnose`): fixed-target evidence
//! collection, stable evidence IDs, bounded summary and revision diffs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rmcp::{
    ErrorData as McpError,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::CallToolResult,
    schemars, tool, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::evidence::{redact_text, redact_value};
use crate::server::core::NeovimMcpServer;
use crate::server::debug::{LUA_CONFIG, LUA_LANGUAGE, LUA_RUNTIME, run_probe};

pub const MAX_INPUT_BYTES: usize = 16 * 1024;
pub const DEFAULT_BUDGET_MS: u64 = 1500;
pub const MAX_BUDGET_MS: u64 = 5000;
pub const SUMMARY_MAX_BYTES: usize = 4096;
pub const MAX_VERSIONS: usize = 32;
pub const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;
pub const CACHE_TTL: Duration = Duration::from_secs(60);
pub const DEFAULT_PAGE_LIMIT: usize = 50;
pub const MAX_PAGE_LIMIT: usize = 200;

const LUA_DIAGNOSIS: &str = include_str!("lua/debug/diagnosis.lua");
const TOPICS: [&str; 6] = ["keymap", "option", "command", "plugin", "autocmd", "lsp"];
const MODES: [&str; 8] = ["n", "i", "v", "x", "s", "o", "c", "t"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnoseAction {
    Sample,
    Expand,
    Page,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnoseDetail {
    Summary,
    Normal,
    Full,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct DiagnoseRequest {
    /// Unique identifier for the target Neovim instance
    pub connection_id: String,
    /// Action: sample (default), expand a frozen evidence id, or page a frozen revision
    #[serde(default)]
    pub action: Option<DiagnoseAction>,
    /// Topic: keymap, option, command, plugin, autocmd or lsp (required for sample)
    #[serde(default)]
    pub topic: Option<String>,
    /// Topic target: keymap mode/lhs; option/command/plugin name; autocmd event; lsp buffer
    #[serde(default)]
    pub target: Option<Value>,
    /// Optional fixed scalar expectations compared against observed fields
    #[serde(default)]
    pub expected: Option<Value>,
    /// Detail level: summary (default, <= 4096 bytes), normal or full
    #[serde(default)]
    pub detail: Option<DiagnoseDetail>,
    /// Total sampling budget in milliseconds (1..5000, default 1500)
    #[serde(default)]
    pub budget_ms: Option<u64>,
    /// Revision to diff against; requires a complete earlier snapshot
    #[serde(default)]
    pub since_revision: Option<String>,
    /// Frozen revision for expand/page
    #[serde(default)]
    pub revision: Option<String>,
    /// Evidence id for expand
    #[serde(default)]
    pub evidence_id: Option<String>,
    /// Opaque cursor returned by a previous page
    #[serde(default)]
    pub cursor: Option<String>,
    /// Records per page for full/page responses (default 50, maximum 200)
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    revision: String,
    session_id: String,
    connection_id: String,
    generation: u64,
    topic: String,
    target_key: String,
    created: Instant,
    status: String,
    complete: bool,
    observed: Vec<Value>,
    inferred: Vec<Value>,
    unknown: Vec<Value>,
    evidence: Vec<Value>,
    evidence_by_id: BTreeMap<String, Value>,
    facts: BTreeMap<String, Value>,
    size_bytes: usize,
}

impl Snapshot {
    fn evidence_refs(&self) -> Vec<String> {
        self.evidence
            .iter()
            .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    fn is_expired(&self, now: Instant) -> bool {
        now.duration_since(self.created) > CACHE_TTL
    }
}

struct CacheInner {
    snapshots: BTreeMap<String, Snapshot>,
    order: VecDeque<String>,
    bytes: usize,
}

pub struct DiagnosisCache {
    inner: Mutex<CacheInner>,
    secret: [u8; 32],
    revision_prefix: String,
    next_revision: AtomicU64,
}

impl Default for DiagnosisCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosisCache {
    pub fn new() -> Self {
        let mut secret = [0u8; 32];
        let seed = format!(
            "{}:{}:{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            std::ptr::addr_of!(secret) as usize
        );
        secret.copy_from_slice(blake3::hash(seed.as_bytes()).as_bytes());
        let revision_prefix = blake3::hash(&secret).to_hex()[..8].to_string();
        Self {
            inner: Mutex::new(CacheInner {
                snapshots: BTreeMap::new(),
                order: VecDeque::new(),
                bytes: 0,
            }),
            secret,
            revision_prefix,
            next_revision: AtomicU64::new(1),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn prune(&self, inner: &mut CacheInner) {
        let now = Instant::now();
        let expired: Vec<String> = inner
            .snapshots
            .iter()
            .filter(|(_, snapshot)| snapshot.is_expired(now))
            .map(|(revision, _)| revision.clone())
            .collect();
        for revision in expired {
            if let Some(removed) = inner.snapshots.remove(&revision) {
                inner.bytes = inner.bytes.saturating_sub(removed.size_bytes);
                inner.order.retain(|item| item != &revision);
            }
        }
    }

    fn next_revision(&self) -> String {
        format!(
            "{}-r{}",
            self.revision_prefix,
            self.next_revision.fetch_add(1, Ordering::Relaxed)
        )
    }

    pub(crate) fn insert(&self, mut snapshot: Snapshot) -> Result<String, String> {
        let size = serde_json::to_vec(&json!({
            "observed": &snapshot.observed,
            "inferred": &snapshot.inferred,
            "unknown": &snapshot.unknown,
            "evidence": &snapshot.evidence,
            "facts": &snapshot.facts,
        }))
        .map(|bytes| bytes.len())
        .unwrap_or(0);
        if size > MAX_CACHE_BYTES {
            return Err(format!(
                "snapshot is {size} bytes and exceeds the {MAX_CACHE_BYTES} byte per-version cache limit; narrow the target or detail"
            ));
        }
        let revision = self.next_revision();
        snapshot.revision = revision.clone();
        snapshot.size_bytes = size;
        let mut inner = self.lock();
        self.prune(&mut inner);
        while inner.snapshots.len() >= MAX_VERSIONS
            || inner.bytes.saturating_add(size) > MAX_CACHE_BYTES
        {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };
            if let Some(removed) = inner.snapshots.remove(&oldest) {
                inner.bytes = inner.bytes.saturating_sub(removed.size_bytes);
            }
        }
        inner.bytes = inner.bytes.saturating_add(size);
        inner.order.push_back(revision.clone());
        inner.snapshots.insert(revision.clone(), snapshot);
        Ok(revision)
    }

    pub(crate) fn get(&self, revision: &str) -> Option<Snapshot> {
        let mut inner = self.lock();
        self.prune(&mut inner);
        inner.snapshots.get(revision).cloned()
    }

    pub fn clear_connection(&self, connection_id: &str) {
        let mut inner = self.lock();
        let revisions: Vec<String> = inner
            .snapshots
            .iter()
            .filter(|(_, snapshot)| snapshot.connection_id == connection_id)
            .map(|(revision, _)| revision.clone())
            .collect();
        for revision in revisions {
            if let Some(removed) = inner.snapshots.remove(&revision) {
                inner.bytes = inner.bytes.saturating_sub(removed.size_bytes);
                inner.order.retain(|item| item != &revision);
            }
        }
    }

    fn cursor_signature(&self, revision: &str, offset: usize) -> String {
        let input = format!("{revision}|{offset}");
        let hash = blake3::keyed_hash(&self.secret, input.as_bytes());
        hash.to_hex()[..16].to_string()
    }

    fn encode_cursor(&self, revision: &str, offset: usize) -> String {
        format!("{offset:x}.{}", self.cursor_signature(revision, offset))
    }

    fn decode_cursor(&self, revision: &str, cursor: &str) -> Option<usize> {
        let (offset_hex, signature) = cursor.split_once('.')?;
        if offset_hex.is_empty() || offset_hex.len() > 16 || signature.len() != 16 {
            return None;
        }
        let offset = usize::from_str_radix(offset_hex, 16).ok()?;
        if signature != self.cursor_signature(revision, offset) {
            return None;
        }
        Some(offset)
    }

    pub fn usage(&self) -> (usize, usize) {
        let mut inner = self.lock();
        self.prune(&mut inner);
        (inner.snapshots.len(), inner.bytes)
    }
}

fn invalid_params(message: impl Into<String>) -> McpError {
    McpError::invalid_params(
        redact_text(&message.into()),
        Some(json!({ "error_type": "invalid_params" })),
    )
}

fn invalid_request(message: impl Into<String>, data: Value) -> McpError {
    McpError::invalid_request(redact_text(&message.into()), Some(redact_value(data)))
}

fn redacted_error(error: McpError) -> McpError {
    McpError {
        code: error.code,
        message: redact_text(&error.message).into(),
        data: error.data.map(redact_value),
    }
}

fn is_timeout(error: &McpError) -> bool {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("error_type"))
        .and_then(Value::as_str)
        == Some("timeout")
        || error.message.starts_with("Timeout:")
}

enum ProbeFailure {
    Timeout,
    Error(McpError),
}

impl ProbeFailure {
    fn into_error(self) -> McpError {
        match self {
            ProbeFailure::Timeout => McpError::internal_error(
                "diagnosis sampling budget expired",
                Some(json!({ "error_type": "timeout" })),
            ),
            ProbeFailure::Error(error) => redacted_error(error),
        }
    }
}

fn remaining(deadline: Instant) -> Option<Duration> {
    let now = Instant::now();
    (deadline > now).then(|| deadline - now)
}

async fn probe_until(
    client: &dyn crate::neovim::NeovimClientTrait,
    lua: &str,
    params: &Value,
    deadline: Instant,
) -> Result<(Value, Vec<String>), ProbeFailure> {
    let Some(timeout) = remaining(deadline) else {
        return Err(ProbeFailure::Timeout);
    };
    match run_probe(client, lua, params, timeout).await {
        Ok(value) => Ok(value),
        Err(error) if is_timeout(&error) => Err(ProbeFailure::Timeout),
        Err(error) => Err(ProbeFailure::Error(redacted_error(error))),
    }
}

struct ParsedTarget {
    value: Value,
    canonical: String,
    buffer: Option<u64>,
    window: Option<u64>,
    mode: Option<String>,
    lhs: Option<String>,
    name: Option<String>,
    module: Option<String>,
    event: Option<String>,
    group: Option<String>,
}

fn allowed_target_fields(topic: &str) -> &'static [&'static str] {
    match topic {
        "keymap" => &["mode", "lhs", "buffer", "window"],
        "option" => &["name", "buffer", "window"],
        "command" => &["name", "buffer"],
        "plugin" => &["name", "module", "filter"],
        "autocmd" => &["event", "group", "buffer"],
        "lsp" => &["buffer"],
        _ => &[],
    }
}

fn target_u64(map: &Map<String, Value>, key: &str) -> Result<Option<u64>, McpError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .filter(|value| *value >= 1)
            .map(Some)
            .ok_or_else(|| invalid_params(format!("target.{key} must be a positive integer"))),
        Some(_) => Err(invalid_params(format!(
            "target.{key} must be a positive integer"
        ))),
    }
}

fn target_string(
    map: &Map<String, Value>,
    key: &str,
    max: usize,
) -> Result<Option<String>, McpError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            if text.is_empty() || text.len() > max {
                Err(invalid_params(format!(
                    "target.{key} must be a non-empty string of at most {max} bytes"
                )))
            } else {
                Ok(Some(text.clone()))
            }
        }
        Some(_) => Err(invalid_params(format!("target.{key} must be a string"))),
    }
}

fn parse_target(topic: &str, target: Option<&Value>) -> Result<ParsedTarget, McpError> {
    let value = match target {
        Some(Value::Object(_)) => target.cloned().unwrap_or(Value::Null),
        None => Value::Object(Map::new()),
        Some(_) => return Err(invalid_params("target must be an object")),
    };
    let map = value.as_object().expect("object checked");
    let allowed = allowed_target_fields(topic);
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid_params(format!(
                "unknown target field '{key}' for topic '{topic}'; allowed: {}",
                allowed.join(", ")
            )));
        }
    }
    let buffer = target_u64(map, "buffer")?;
    let window = target_u64(map, "window")?;
    let mut mode = None;
    let mut lhs = None;
    let mut name = None;
    let mut module = None;
    let mut event = None;
    let group = target_string(map, "group", 128)?;
    match topic {
        "keymap" => {
            let mode_value = target_string(map, "mode", 8)?
                .ok_or_else(|| invalid_params("keymap target requires mode and lhs"))?;
            if !MODES.contains(&mode_value.as_str()) {
                return Err(invalid_params(format!(
                    "invalid keymap mode '{mode_value}'; expected one of n, i, v, x, s, o, c, t"
                )));
            }
            let lhs_value = target_string(map, "lhs", 256)?
                .ok_or_else(|| invalid_params("keymap target requires mode and lhs"))?;
            mode = Some(mode_value);
            lhs = Some(lhs_value);
        }
        "option" | "command" => {
            name = Some(
                target_string(map, "name", 128)?
                    .ok_or_else(|| invalid_params(format!("{topic} target requires name")))?,
            );
        }
        "plugin" => {
            name = Some(
                target_string(map, "name", 256)?
                    .ok_or_else(|| invalid_params("plugin target requires name"))?,
            );
            module = target_string(map, "module", 256)?;
            let _ = target_string(map, "filter", 256)?;
        }
        "autocmd" => {
            event = Some(
                target_string(map, "event", 128)?
                    .ok_or_else(|| invalid_params("autocmd target requires event"))?,
            );
        }
        "lsp" => {
            if buffer.is_none() {
                return Err(invalid_params("lsp target requires buffer"));
            }
        }
        _ => return Err(invalid_params(format!("unknown topic '{topic}'"))),
    }
    let canonical = serde_json::to_string(&json!({
        "topic": topic,
        "buffer": buffer,
        "window": window,
        "mode": mode,
        "lhs": lhs,
        "name": name,
        "module": module,
        "event": event,
        "group": group,
    }))
    .unwrap_or_default();
    Ok(ParsedTarget {
        value,
        canonical,
        buffer,
        window,
        mode,
        lhs,
        name,
        module,
        event,
        group,
    })
}

fn expected_fields(topic: &str) -> &'static [&'static str] {
    match topic {
        "keymap" => &[
            "scope",
            "lhs",
            "rhs",
            "expr",
            "silent",
            "noremap",
            "nowait",
            "desc",
            "effective",
        ],
        "option" => &[
            "value",
            "global_value",
            "local_value",
            "was_set",
            "scope",
            "type",
            "last_set_script",
        ],
        "command" => &["scope", "name", "effective"],
        "plugin" => &[
            "installed",
            "loaded",
            "default",
            "user",
            "cache",
            "effective",
            "backend",
            "dependency_loaded",
        ],
        "autocmd" => &["matched", "pattern", "event"],
        "lsp" => &["attached", "client", "definition_available"],
        _ => &[],
    }
}

fn parse_expected(
    topic: &str,
    expected: Option<&Value>,
) -> Result<BTreeMap<String, Value>, McpError> {
    let Some(expected) = expected else {
        return Ok(BTreeMap::new());
    };
    let Some(map) = expected.as_object() else {
        return Err(invalid_params(
            "expected must be an object of scalar fields",
        ));
    };
    let allowed = expected_fields(topic);
    let mut out = BTreeMap::new();
    for (key, value) in map {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid_params(format!(
                "unknown expected field '{key}' for topic '{topic}'; allowed: {}",
                allowed.join(", ")
            )));
        }
        if !matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_)) {
            return Err(invalid_params(format!(
                "expected.{key} must be a string, number or boolean scalar"
            )));
        }
        out.insert(key.clone(), value.clone());
    }
    Ok(out)
}

fn short_id(prefix: &str, key: &str) -> String {
    let digest = blake3::hash(key.as_bytes()).to_hex();
    format!("{prefix}:{}", &digest[..12])
}

fn record_source(record: &Value) -> String {
    let registered = record.get("registered_at").and_then(Value::as_object);
    let definition = record.get("definition").and_then(Value::as_object);
    let script = registered
        .and_then(|map| map.get("script"))
        .and_then(Value::as_str)
        .or_else(|| {
            definition
                .and_then(|map| map.get("source"))
                .and_then(Value::as_str)
        });
    let line = registered
        .and_then(|map| map.get("line"))
        .and_then(Value::as_u64)
        .or_else(|| {
            definition
                .and_then(|map| map.get("line"))
                .and_then(Value::as_u64)
        });
    match (script, line) {
        (Some(script), Some(line)) => format!("{script}:{line}"),
        (Some(script), None) => script.to_string(),
        (None, _) => "nvim api".to_string(),
    }
}

struct EvidenceSet {
    evidence: Vec<Value>,
    by_id: BTreeMap<String, Value>,
    facts: BTreeMap<String, Value>,
    facts_evidence: BTreeMap<String, Vec<String>>,
}

impl EvidenceSet {
    fn new() -> Self {
        Self {
            evidence: Vec::new(),
            by_id: BTreeMap::new(),
            facts: BTreeMap::new(),
            facts_evidence: BTreeMap::new(),
        }
    }

    fn add(
        &mut self,
        id: String,
        kind: &str,
        fact: impl Into<String>,
        source: impl Into<String>,
        value: Value,
        details: Value,
    ) -> String {
        let mut id = id;
        if self.by_id.contains_key(&id) {
            let mut suffix = 2;
            loop {
                let candidate = format!("{id}#{suffix}");
                if !self.by_id.contains_key(&candidate) {
                    id = candidate;
                    break;
                }
                suffix += 1;
            }
        }
        let record = json!({
            "id": id,
            "kind": kind,
            "fact": fact.into(),
            "source": source.into(),
            "value": value,
            "details": details,
            "state": "observed",
        });
        self.evidence.push(record.clone());
        self.by_id.insert(id.clone(), record);
        id
    }

    fn fact(&mut self, key: &str, value: Value, evidence: &[String]) {
        self.facts.insert(key.to_string(), value);
        self.facts_evidence
            .insert(key.to_string(), evidence.to_vec());
    }
}

fn context_matches(before: &Value, after: &Value) -> bool {
    let fields = ["pid", "current_win", "current_buf", "current_tab", "mode"];
    for field in fields {
        if before.get(field) != after.get(field) {
            return false;
        }
    }
    for path in [
        "/target/window",
        "/target/buffer",
        "/target/relation_ok",
        "/target/changedtick",
        "/target/name",
        "/focus/window",
        "/focus/buffer",
    ] {
        let get = |value: &Value| -> Value {
            let mut current = value;
            for part in path.trim_start_matches('/').split('/') {
                current = current.get(part).unwrap_or(&Value::Null);
            }
            current.clone()
        };
        if get(before) != get(after) {
            return false;
        }
    }
    true
}

struct RawTopic {
    data: Value,
    extra: Value,
    complete: bool,
    gaps: Vec<Value>,
}

async fn raw_probe(
    client: &dyn crate::neovim::NeovimClientTrait,
    topic: &str,
    target: &ParsedTarget,
    deadline: Instant,
) -> Result<RawTopic, ProbeFailure> {
    let mut gaps = Vec::new();
    let mut complete = true;
    let mut extra = Value::Null;
    let data = match topic {
        "keymap" => {
            let params = json!({
                "op": "keymap",
                "mode": target.mode,
                "lhs": target.lhs,
                "buffer": target.buffer,
                "window": target.window,
            });
            let result = match probe_until(client, LUA_CONFIG, &params, deadline).await {
                Ok((data, _)) => data,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "keymap"}));
                    complete = false;
                    Value::Null
                }
                Err(error) => return Err(error),
            };
            let has_effective = result
                .get("effective")
                .is_some_and(|value| !value.is_null());
            let has_definitions = result
                .get("definitions")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty());
            if !result.is_null() && !has_effective && !has_definitions && target.lhs.is_some() {
                let mut other_modes_requested: Vec<&str> = Vec::new();
                let mut params_list: Vec<Value> = Vec::new();
                for mode in MODES {
                    if Some(mode) == target.mode.as_deref() {
                        continue;
                    }
                    other_modes_requested.push(mode);
                    params_list.push(json!({
                        "op": "keymap",
                        "mode": mode,
                        "lhs": target.lhs,
                        "buffer": target.buffer,
                        "window": target.window,
                    }));
                }
                let futures = params_list
                    .iter()
                    .map(|params| probe_until(client, LUA_CONFIG, params, deadline));
                let results = futures::future::join_all(futures).await;
                let mut other = Map::new();
                for (mode, result) in other_modes_requested.into_iter().zip(results) {
                    match result {
                        Ok((value, _)) => {
                            let definitions = value
                                .get("definitions")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            if !definitions.is_empty() {
                                other.insert(mode.to_string(), Value::Array(definitions));
                            }
                        }
                        Err(ProbeFailure::Timeout) => {
                            complete = false;
                            gaps.push(json!({"kind": "timeout", "collector": format!("keymap_other_mode:{mode}")}));
                        }
                        Err(error) => return Err(error),
                    }
                }
                extra = json!({ "other_modes": Value::Object(other) });
            }
            result
        }
        "option" => {
            let params = json!({
                "op": "option",
                "name": target.name,
                "buffer": target.buffer,
                "window": target.window,
            });
            match probe_until(client, LUA_CONFIG, &params, deadline).await {
                Ok((data, _)) => data,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "option"}));
                    complete = false;
                    Value::Null
                }
                Err(error) => return Err(error),
            }
        }
        "command" => {
            let params = json!({
                "op": "command",
                "name": target.name,
                "buffer": target.buffer,
            });
            match probe_until(client, LUA_CONFIG, &params, deadline).await {
                Ok((data, _)) => data,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "command"}));
                    complete = false;
                    Value::Null
                }
                Err(error) => return Err(error),
            }
        }
        "autocmd" => {
            let params = json!({
                "op": "autocmd",
                "event": target.event,
                "group": target.group,
            });
            match probe_until(client, LUA_CONFIG, &params, deadline).await {
                Ok((data, _)) => data,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "autocmd"}));
                    complete = false;
                    Value::Null
                }
                Err(error) => return Err(error),
            }
        }
        "lsp" => {
            let params = json!({
                "op": "lsp",
                "buffer": target.buffer,
            });
            match probe_until(client, LUA_LANGUAGE, &params, deadline).await {
                Ok((data, _)) => data,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "lsp"}));
                    complete = false;
                    Value::Null
                }
                Err(error) => return Err(error),
            }
        }
        "plugin" => {
            let name = target.name.clone().unwrap_or_default();
            let module = target
                .module
                .clone()
                .unwrap_or_else(|| name.replace('-', "_"));
            let runtime_params = json!({"op": "runtime", "module": module});
            let plugin_params = json!({"op": "plugin", "name": name});
            let layers_params = json!({"op": "plugin_layers", "module": module});
            let (runtime, plugin, layers) = tokio::join!(
                probe_until(client, LUA_RUNTIME, &runtime_params, deadline),
                probe_until(client, LUA_RUNTIME, &plugin_params, deadline),
                probe_until(client, LUA_DIAGNOSIS, &layers_params, deadline),
            );
            let mut runtime_data = Value::Null;
            match runtime {
                Ok((value, _)) => runtime_data = value,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "plugin_runtime"}));
                    complete = false;
                }
                Err(error) => return Err(error),
            }
            let mut plugin_data = Value::Null;
            match plugin {
                Ok((value, _)) => plugin_data = value,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "plugin_state"}));
                    complete = false;
                }
                Err(error) => return Err(error),
            }
            let mut layers_data = Value::Null;
            match layers {
                Ok((value, _)) => layers_data = value,
                Err(ProbeFailure::Timeout) => {
                    gaps.push(json!({"kind": "timeout", "collector": "plugin_layers"}));
                    complete = false;
                }
                Err(error) => return Err(error),
            }
            json!({
                "runtime": runtime_data,
                "plugin": plugin_data,
                "layers": layers_data,
            })
        }
        other => {
            return Err(ProbeFailure::Error(invalid_params(format!(
                "unknown topic '{other}'"
            ))));
        }
    };
    Ok(RawTopic {
        data,
        extra,
        complete,
        gaps,
    })
}

fn scalar_field(value: &Value, key: &str) -> Option<Value> {
    match value.get(key) {
        Some(item @ Value::String(_))
        | Some(item @ Value::Number(_))
        | Some(item @ Value::Bool(_)) => Some(item.clone()),
        _ => None,
    }
}

fn context_evidence(
    set: &mut EvidenceSet,
    target: &ParsedTarget,
    context: &Value,
) -> Option<String> {
    let target_obj = context.get("target")?;
    let id = set.add(
        short_id("ctx", &target.canonical),
        "context",
        "target window, buffer, focus and changedtick were resolved",
        "nvim_get_current_win/buf/tabpage and nvim_buf_get_changedtick",
        json!({
            "pid": context.get("pid"),
            "version": context.get("version"),
            "target": target_obj,
            "focus": context.get("focus"),
            "mode": context.get("mode"),
        }),
        json!({ "requested_target": target.value }),
    );
    set.fact(
        "target_buffer",
        target_obj.get("buffer").cloned().unwrap_or(Value::Null),
        std::slice::from_ref(&id),
    );
    set.fact(
        "target_window",
        target_obj.get("window").cloned().unwrap_or(Value::Null),
        std::slice::from_ref(&id),
    );
    Some(id)
}

fn build_keymap(
    target: &ParsedTarget,
    raw: &RawTopic,
    set: &mut EvidenceSet,
    inferred: &mut Vec<Value>,
    unknown: &mut Vec<Value>,
) -> bool {
    let data = &raw.data;
    if data.is_null() {
        return false;
    }
    let mode = target.mode.as_deref().unwrap_or("");
    let lhs = target.lhs.as_deref().unwrap_or("");
    let definitions = data
        .get("definitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut local_ids = Vec::new();
    let mut global_ids = Vec::new();
    let mut all_ids = Vec::new();
    for definition in &definitions {
        let scope = definition
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let scope_key = if scope == "global" {
            "global".to_string()
        } else {
            format!("{scope}|buf={:?}", target.buffer)
        };
        let id = set.add(
            short_id("km", &format!("{mode}|{lhs}|{scope_key}")),
            "keymap_definition",
            format!("{scope} mapping for {lhs} in mode {mode}"),
            record_source(definition),
            definition.clone(),
            json!({ "mode": mode, "lhs": lhs, "scope": scope }),
        );
        all_ids.push(id.clone());
        if scope == "global" {
            global_ids.push(id);
        } else {
            local_ids.push(id);
        }
    }
    let effective = data.get("effective").filter(|value| !value.is_null());
    let mut effective_id = None;
    if let Some(effective) = effective {
        let scope = effective
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let id = set.add(
            short_id("kme", &format!("{mode}|{lhs}|effective")),
            "keymap_effective",
            format!("effective mapping for {lhs} in mode {mode} comes from {scope}"),
            record_source(effective),
            effective.clone(),
            json!({ "mode": mode, "lhs": lhs, "scope": scope }),
        );
        for key in [
            "scope", "lhs", "rhs", "expr", "silent", "noremap", "nowait", "desc",
        ] {
            if let Some(value) = scalar_field(effective, key) {
                set.fact(key, value, std::slice::from_ref(&id));
            }
        }
        set.fact("effective", Value::Bool(true), std::slice::from_ref(&id));
        if scope == "global" {
            set.fact(
                "scope",
                Value::String("global".to_string()),
                std::slice::from_ref(&id),
            );
        } else {
            set.fact(
                "scope",
                Value::String(scope.to_string()),
                std::slice::from_ref(&id),
            );
        }
        effective_id = Some(id);
    } else {
        set.fact("effective", Value::Bool(false), &all_ids);
    }
    if let Some(effective_id) = &effective_id {
        if !local_ids.is_empty() && !global_ids.is_empty() {
            let mut refs = vec![effective_id.clone()];
            refs.extend(local_ids.iter().cloned());
            refs.extend(global_ids.iter().cloned());
            inferred.push(json!({
                "claim": "local mapping shadows the global mapping for the same key",
                "evidence": refs,
            }));
        } else {
            let scope = effective
                .and_then(|value| value.get("scope"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            inferred.push(json!({
                "claim": format!("the effective mapping comes from the {scope} definition"),
                "evidence": [effective_id],
            }));
        }
    }
    let other_modes = raw
        .extra
        .get("other_modes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut other_ids = Vec::new();
    for (other_mode, definitions) in other_modes {
        if let Some(definitions) = definitions.as_array() {
            for definition in definitions {
                let scope = definition
                    .get("scope")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let id = set.add(
                    short_id("kmo", &format!("{lhs}|{other_mode}|{scope}")),
                    "keymap_other_mode",
                    format!("mapping for {lhs} exists in mode {other_mode}"),
                    record_source(definition),
                    definition.clone(),
                    json!({ "mode": other_mode, "lhs": lhs, "scope": scope }),
                );
                other_ids.push(id);
            }
        }
    }
    let has_mapping = effective_id.is_some() || !other_ids.is_empty() || !all_ids.is_empty();
    unknown.push(json!({
        "kind": "history_not_observed",
        "claim": "callback execution history is not observed; registration does not prove the mapping ran",
        "evidence": [],
    }));
    if effective_id.is_none() {
        if other_ids.is_empty() {
            unknown.push(json!({
                "kind": "no_mapping",
                "claim": format!("no mapping for {lhs} exists in mode {mode} or other queried modes"),
                "evidence": all_ids,
            }));
        } else {
            inferred.push(json!({
                "claim": format!("mapping for {lhs} exists only in other mode(s)"),
                "evidence": other_ids,
            }));
        }
    }
    raw.complete && has_mapping
}

fn build_option(
    target: &ParsedTarget,
    raw: &RawTopic,
    set: &mut EvidenceSet,
    inferred: &mut Vec<Value>,
    unknown: &mut Vec<Value>,
) -> bool {
    let data = &raw.data;
    if data.is_null() {
        return false;
    }
    let name = target.name.as_deref().unwrap_or("");
    let value_id = set.add(
        short_id("opt", &format!("{name}|value|{}", target.canonical)),
        "option_value",
        format!("effective value of option {name}"),
        data.get("basis")
            .and_then(Value::as_str)
            .unwrap_or("nvim_get_option_value"),
        json!({
            "name": name,
            "value": data.get("value"),
            "value_known": data.get("value_known"),
            "scope": data.get("scope"),
            "type": data.get("type"),
        }),
        json!({ "context": data.get("context") }),
    );
    let mut refs = vec![value_id.clone()];
    for key in ["value", "was_set", "scope", "type"] {
        if let Some(value) = scalar_field(data, key) {
            set.fact(key, value, std::slice::from_ref(&value_id));
        }
    }
    let global_id = set.add(
        short_id("opt", &format!("{name}|global")),
        "option_global",
        format!("global value of option {name}"),
        "nvim_get_option_value without a window or buffer",
        json!({ "name": name, "global_value": data.get("global_value") }),
        json!({}),
    );
    refs.push(global_id.clone());
    if let Some(value) = scalar_field(data, "global_value") {
        set.fact("global_value", value, std::slice::from_ref(&global_id));
    }
    let local_present = data
        .get("local_value")
        .is_some_and(|value| !value.is_null());
    let local_id = if local_present {
        let id = set.add(
            short_id("opt", &format!("{name}|local|{}", target.canonical)),
            "option_local",
            format!("target-scoped value of option {name}"),
            "nvim_get_option_value for the target window or buffer",
            json!({ "name": name, "local_value": data.get("local_value") }),
            json!({ "context": data.get("context") }),
        );
        if let Some(value) = scalar_field(data, "local_value") {
            set.fact("local_value", value, std::slice::from_ref(&id));
        }
        refs.push(id.clone());
        Some(id)
    } else {
        None
    };
    let origin_id = set.add(
        short_id("opt", &format!("{name}|origin|{}", target.canonical)),
        "option_origin",
        format!("last set origin of option {name}"),
        "nvim_get_option_info2",
        json!({
            "last_set": data.get("last_set"),
            "was_set": data.get("was_set"),
        }),
        json!({}),
    );
    refs.push(origin_id.clone());
    if let Some(script) = data
        .get("last_set")
        .and_then(|origin| origin.get("script"))
        .and_then(Value::as_str)
    {
        set.fact(
            "last_set_script",
            Value::String(script.to_string()),
            std::slice::from_ref(&origin_id),
        );
    }
    if local_id.is_some()
        && data.get("local_value") != data.get("global_value")
        && data
            .get("local_value")
            .is_some_and(|value| !value.is_null())
    {
        let mut evidence = vec![value_id.clone()];
        if let Some(local) = local_id {
            evidence.push(local);
        }
        evidence.push(global_id);
        inferred.push(json!({
            "claim": format!("the target-scoped value of {name} overrides its global value"),
            "evidence": evidence,
        }));
    }
    if data.get("value_known") == Some(&Value::Bool(false)) {
        unknown.push(json!({
            "kind": "option_value_unknown",
            "claim": format!("the effective value of {name} could not be read"),
            "evidence": [value_id],
        }));
        return false;
    }
    raw.complete
}

fn build_command(
    target: &ParsedTarget,
    raw: &RawTopic,
    set: &mut EvidenceSet,
    inferred: &mut Vec<Value>,
    unknown: &mut Vec<Value>,
) -> bool {
    let data = &raw.data;
    if data.is_null() {
        return false;
    }
    let name = target.name.as_deref().unwrap_or("");
    let definitions = data
        .get("definitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut global_ids = Vec::new();
    let mut local_ids = Vec::new();
    let mut all_ids = Vec::new();
    for definition in &definitions {
        let scope = definition
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let id = set.add(
            short_id("cmd", &format!("{name}|{scope}")),
            "command_definition",
            format!("{scope} user command {name}"),
            record_source(definition),
            definition.clone(),
            json!({ "name": name, "scope": scope }),
        );
        all_ids.push(id.clone());
        if scope == "global" {
            global_ids.push(id);
        } else {
            local_ids.push(id);
        }
    }
    let effective_scope = if let Some(local) = local_ids.first() {
        set.fact(
            "scope",
            Value::String("buffer-local".to_string()),
            std::slice::from_ref(local),
        );
        set.fact("effective", Value::Bool(true), std::slice::from_ref(local));
        set.fact(
            "name",
            Value::String(name.to_string()),
            std::slice::from_ref(local),
        );
        Some("buffer-local")
    } else if let Some(global) = global_ids.first() {
        set.fact(
            "scope",
            Value::String("global".to_string()),
            std::slice::from_ref(global),
        );
        set.fact("effective", Value::Bool(true), std::slice::from_ref(global));
        set.fact(
            "name",
            Value::String(name.to_string()),
            std::slice::from_ref(global),
        );
        Some("global")
    } else {
        set.fact("effective", Value::Bool(false), &[]);
        None
    };
    if let Some(local) = local_ids.first()
        && let Some(global) = global_ids.first()
    {
        inferred.push(json!({
            "claim": format!("the buffer-local definition of {name} shadows the global command"),
            "evidence": [local.clone(), global.clone()],
        }));
    } else if let Some(scope) = effective_scope {
        let refs = if scope == "global" {
            &global_ids
        } else {
            &local_ids
        };
        if let Some(first) = refs.first() {
            inferred.push(json!({
                "claim": format!("the effective definition of {name} is the {scope} command"),
                "evidence": [first.clone()],
            }));
        }
    }
    if definitions.is_empty() {
        unknown.push(json!({
            "kind": "command_missing",
            "claim": format!("no user command named {name} is defined for the target buffer"),
            "evidence": [],
        }));
    } else {
        unknown.push(json!({
            "kind": "history_not_observed",
            "claim": "command execution history is not observed; definition does not prove it ran",
            "evidence": [],
        }));
    }
    raw.complete && !definitions.is_empty()
}

fn build_plugin(
    target: &ParsedTarget,
    raw: &RawTopic,
    set: &mut EvidenceSet,
    inferred: &mut Vec<Value>,
    unknown: &mut Vec<Value>,
) -> bool {
    let data = &raw.data;
    if data.is_null() {
        return false;
    }
    let name = target.name.as_deref().unwrap_or("");
    let module = target
        .module
        .clone()
        .unwrap_or_else(|| name.replace('-', "_"));
    let runtime = data.get("runtime").unwrap_or(&Value::Null);
    let plugin = data.get("plugin").unwrap_or(&Value::Null);
    let layers = data.get("layers").unwrap_or(&Value::Null);
    let mut complete = raw.complete;

    let candidates = runtime
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let installed = !candidates.is_empty();
    let discovery_id = set.add(
        short_id("plugin", &format!("{module}|discovery")),
        "plugin_discovery",
        format!(
            "module {module} has {} runtimepath candidate(s) (discovery only; not loaded)",
            candidates.len()
        ),
        runtime
            .get("basis")
            .and_then(Value::as_str)
            .unwrap_or("runtimepath"),
        json!({
            "module": module,
            "installed": installed,
            "candidates": candidates,
        }),
        json!({}),
    );
    set.fact(
        "installed",
        Value::Bool(installed),
        std::slice::from_ref(&discovery_id),
    );

    let loaded = runtime
        .get("loaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let loaded_id = set.add(
        short_id("plugin", &format!("{module}|loaded")),
        "plugin_loaded",
        if loaded {
            format!("module {module} is present in package.loaded")
        } else {
            format!("module {module} is not present in package.loaded")
        },
        "package.loaded",
        json!({
            "module": module,
            "loaded": loaded,
            "loaded_source": runtime.get("loaded_source"),
            "package_path_hit": runtime.get("package_path_hit"),
        }),
        json!({}),
    );
    set.fact(
        "loaded",
        Value::Bool(loaded),
        std::slice::from_ref(&loaded_id),
    );

    let mut manager_ids = Vec::new();
    if let Some(plugins) = plugin.get("plugins").and_then(Value::as_array) {
        for record in plugins {
            let plugin_name = record.get("name").and_then(Value::as_str).unwrap_or(name);
            let id = set.add(
                short_id("plugin", &format!("{module}|manager|{plugin_name}")),
                "plugin_manager_state",
                format!("plugin manager record for {plugin_name}"),
                plugin
                    .get("basis")
                    .and_then(Value::as_str)
                    .unwrap_or("plugin manager table"),
                record.clone(),
                json!({}),
            );
            manager_ids.push(id);
        }
    }

    let supported = layers
        .get("supported")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let layer_names = ["default", "user", "cache", "effective"];
    let mut layer_ids: BTreeMap<&str, String> = BTreeMap::new();
    if supported {
        let adapter_id = set.add(
            short_id("plugin", &format!("{module}|adapter")),
            "plugin_config_adapter",
            format!(
                "reviewed configuration adapter {} for {module}",
                layers
                    .get("adapter")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ),
            layers
                .get("basis")
                .and_then(Value::as_str)
                .unwrap_or("reviewed adapter"),
            json!({
                "module": module,
                "adapter": layers.get("adapter"),
                "supported": supported,
                "loaded": layers.get("loaded"),
            }),
            json!({}),
        );
        for layer in layer_names {
            let layer_value = layers.get("layers").and_then(|value| value.get(layer));
            let known = layer_value
                .and_then(|value| value.get("known"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if known {
                let value = layer_value
                    .and_then(|value| value.get("value"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let id = set.add(
                    short_id("plugin", &format!("{module}|layer|{layer}")),
                    "plugin_config_layer",
                    format!("configuration layer {layer} for {module}"),
                    layers
                        .get("basis")
                        .and_then(Value::as_str)
                        .unwrap_or("rawget on package.loaded"),
                    json!({ "module": module, "layer": layer, "value": value }),
                    json!({ "adapter_evidence": adapter_id }),
                );
                if let Some(scalar) = scalar_field(
                    layers
                        .get("layers")
                        .and_then(|v| v.get(layer))
                        .unwrap_or(&Value::Null),
                    "value",
                ) {
                    set.fact(layer, scalar, std::slice::from_ref(&id));
                }
                layer_ids.insert(layer, id);
            } else {
                complete = false;
                let reason = layer_value
                    .and_then(|value| value.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("layer is unavailable");
                unknown.push(json!({
                    "kind": "plugin_layer_missing",
                    "layer": layer,
                    "claim": reason,
                    "evidence": [adapter_id.clone()],
                }));
            }
        }
        let backend_known = layers
            .get("backend")
            .and_then(|value| value.get("known"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if backend_known {
            let backend_value = layers
                .get("backend")
                .and_then(|v| v.get("value"))
                .cloned()
                .unwrap_or(Value::Null);
            let id = set.add(
                short_id("plugin", &format!("{module}|backend")),
                "plugin_backend",
                format!("effective backend for {module}"),
                layers
                    .get("basis")
                    .and_then(Value::as_str)
                    .unwrap_or("rawget on package.loaded"),
                json!({ "module": module, "backend": backend_value }),
                json!({}),
            );
            if let Some(scalar) =
                scalar_field(layers.get("backend").unwrap_or(&Value::Null), "value")
            {
                set.fact("backend", scalar, &[id]);
            }
        }
        let dep_known = layers
            .get("dependencies")
            .and_then(|value| value.get("known"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut dep_id = None;
        if dep_known {
            let dep_value = layers
                .get("dependencies")
                .and_then(|v| v.get("value"))
                .cloned()
                .unwrap_or(Value::Null);
            let id = set.add(
                short_id("plugin", &format!("{module}|dependency")),
                "plugin_dependency",
                format!("dependency state for {module}"),
                layers
                    .get("basis")
                    .and_then(Value::as_str)
                    .unwrap_or("rawget on package.loaded"),
                json!({ "module": module, "dependency_loaded": dep_value }),
                json!({}),
            );
            if let Some(scalar) =
                scalar_field(layers.get("dependencies").unwrap_or(&Value::Null), "value")
            {
                set.fact("dependency_loaded", scalar, std::slice::from_ref(&id));
            }
            dep_id = Some(id);
        }
        let layer_value = |layer: &str| -> Option<Value> {
            layers
                .get("layers")
                .and_then(|value| value.get(layer))
                .and_then(|value| value.get("value"))
                .cloned()
        };
        if let (Some(effective), Some(cache)) = (layer_value("effective"), layer_value("cache"))
            && effective != cache
            && let (Some(effective_id), Some(cache_id)) =
                (layer_ids.get("effective"), layer_ids.get("cache"))
        {
            let mut evidence = vec![cache_id.clone(), effective_id.clone()];
            if let Some(dep) = &dep_id {
                evidence.push(dep.clone());
            }
            inferred.push(json!({
                "claim": "effective configuration differs from the cached configuration",
                "evidence": evidence,
            }));
        }
        if let (Some(dep), Some(dep_id)) = (
            scalar_field(layers.get("dependencies").unwrap_or(&Value::Null), "value"),
            &dep_id,
        ) && dep == Value::Bool(false)
            && let (Some(effective_id), Some(cache_id)) =
                (layer_ids.get("effective"), layer_ids.get("cache"))
        {
            inferred.push(json!({
                "claim": "a missing dependency may explain the fallback from the cached value to the effective value (inferred, not proven)",
                "evidence": [dep_id.clone(), cache_id.clone(), effective_id.clone()],
            }));
        }
    } else {
        complete = false;
        for layer in layer_names {
            unknown.push(json!({
                "kind": "plugin_layer_missing",
                "layer": layer,
                "claim": "no reviewed configuration adapter exists for this module",
                "evidence": [],
            }));
        }
    }
    if installed && !loaded {
        inferred.push(json!({
            "claim": format!("module {module} is discovered on the runtimepath but is not loaded"),
            "evidence": [discovery_id.clone(), loaded_id.clone()],
        }));
    } else if !installed && !loaded {
        unknown.push(json!({
            "kind": "installation_not_proven",
            "claim": format!("module {module} has no runtimepath candidate and is not loaded; installation status is not proven"),
            "evidence": [discovery_id, loaded_id],
        }));
    }
    let _ = manager_ids;
    complete && raw.complete
}

fn pattern_matches(pattern: &str, file_name: Option<&str>) -> Option<bool> {
    if pattern.contains(',') || pattern.contains('{') || pattern.contains('[') {
        return None;
    }
    if pattern == "*" {
        return Some(true);
    }
    let file_name = file_name?;
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    if let Some(suffix) = pattern.strip_prefix('*') {
        if suffix.contains('*') || suffix.contains('?') {
            return None;
        }
        return Some(base.ends_with(suffix) || file_name.ends_with(suffix));
    }
    if pattern.contains('*') || pattern.contains('?') {
        return None;
    }
    Some(base == pattern || file_name == pattern)
}

fn build_autocmd(
    target: &ParsedTarget,
    raw: &RawTopic,
    context: &Value,
    set: &mut EvidenceSet,
    inferred: &mut Vec<Value>,
    unknown: &mut Vec<Value>,
) -> bool {
    let data = &raw.data;
    if data.is_null() {
        return false;
    }
    let event = target.event.as_deref().unwrap_or("");
    let target_buffer = context
        .get("target")
        .and_then(|value| value.get("buffer"))
        .and_then(Value::as_u64);
    let file_name = context
        .get("target")
        .and_then(|value| value.get("name"))
        .and_then(Value::as_str);
    let definitions = data
        .get("definitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut definition_ids = Vec::new();
    let mut matched_ids = Vec::new();
    let mut unknown_match = false;
    let mut any_false = false;
    for definition in &definitions {
        let group = definition
            .get("group")
            .and_then(Value::as_str)
            .unwrap_or("");
        let pattern = definition
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or("");
        let scope = definition
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let buffer = definition.get("buffer").and_then(Value::as_u64);
        let (matched, basis) = if let Some(buffer) = buffer {
            (
                Some(target_buffer == Some(buffer)),
                "buffer-local registration compared with the target buffer",
            )
        } else {
            match pattern_matches(pattern, file_name) {
                Some(value) => (
                    Some(value),
                    "simple suffix or exact pattern compared with the target file name",
                ),
                None => (None, "complex pattern cannot be reduced to a simple suffix"),
            }
        };
        let id = set.add(
            short_id(
                "au",
                &format!("{event}|{group}|{pattern}|{scope}|{buffer:?}"),
            ),
            "autocmd_definition",
            match matched {
                Some(true) => {
                    format!("autocmd {event} pattern {pattern:?} matches the target buffer")
                }
                Some(false) => {
                    format!("autocmd {event} pattern {pattern:?} does not match the target buffer")
                }
                None => format!("autocmd {event} pattern {pattern:?} match is unknown"),
            },
            record_source(definition),
            json!({
                "record": definition,
                "match": matched,
                "match_basis": basis,
                "target_buffer": target_buffer,
            }),
            json!({}),
        );
        definition_ids.push(id.clone());
        match matched {
            Some(true) => matched_ids.push(id),
            Some(false) => any_false = true,
            None => unknown_match = true,
        }
    }
    set.fact("event", Value::String(event.to_string()), &definition_ids);
    if definitions.len() == 1
        && let Some(pattern) = definitions[0].get("pattern").and_then(Value::as_str)
    {
        set.fact(
            "pattern",
            Value::String(pattern.to_string()),
            &definition_ids,
        );
    }
    if !matched_ids.is_empty() {
        set.fact("matched", Value::Bool(true), &matched_ids);
        inferred.push(json!({
            "claim": format!("a registered {event} autocmd matches the target buffer (execution is not observed)"),
            "evidence": matched_ids,
        }));
    } else if !definitions.is_empty() && !unknown_match {
        set.fact("matched", Value::Bool(false), &definition_ids);
        inferred.push(json!({
            "claim": format!("no registered {event} autocmd matches the target buffer"),
            "evidence": definition_ids,
        }));
    } else if definitions.is_empty() {
        set.fact("matched", Value::Bool(false), &[]);
        unknown.push(json!({
            "kind": "autocmd_not_registered",
            "claim": format!("no autocmd is registered for event {event}"),
            "evidence": [],
        }));
    }
    if unknown_match {
        unknown.push(json!({
            "kind": "autocmd_match_unknown",
            "claim": "at least one autocmd uses a complex pattern; matching is unknown",
            "evidence": definition_ids,
        }));
        return false;
    }
    let _ = any_false;
    raw.complete
}

fn build_lsp(
    target: &ParsedTarget,
    raw: &RawTopic,
    set: &mut EvidenceSet,
    inferred: &mut Vec<Value>,
    unknown: &mut Vec<Value>,
) -> bool {
    let data = &raw.data;
    if data.is_null() {
        return false;
    }
    let buffer_id = data
        .get("buffer")
        .and_then(|value| value.get("id"))
        .and_then(Value::as_u64);
    let buffer_evidence = set.add(
        short_id("lsp", &format!("buffer|{buffer_id:?}")),
        "lsp_buffer",
        format!("language server state for buffer {buffer_id:?}"),
        data.get("basis")
            .and_then(Value::as_str)
            .unwrap_or("vim.lsp.get_clients()"),
        data.get("buffer").cloned().unwrap_or(Value::Null),
        json!({ "target": target.value }),
    );
    let mut client_ids = Vec::new();
    let mut attached_ids = Vec::new();
    let mut attached_names = Vec::new();
    let clients = data
        .get("clients")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for client in &clients {
        let name = client
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let id_value = client.get("id").and_then(Value::as_u64).unwrap_or(0);
        let attached = client
            .get("attached")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let id = set.add(
            short_id("lsp", &format!("client|{name}|{id_value}")),
            "lsp_client",
            if attached {
                format!("language server client {name} is attached to the target buffer")
            } else {
                format!("language server client {name} is registered but not attached to the target buffer")
            },
            "vim.lsp.get_clients()",
            client.clone(),
            json!({ "process_registered": true, "buffer_attached": attached }),
        );
        client_ids.push(id.clone());
        if attached {
            attached_ids.push(id);
            attached_names.push(name.to_string());
        }
    }
    set.fact(
        "attached",
        Value::Bool(!attached_names.is_empty()),
        &client_ids,
    );
    if let Some(definition) = data
        .get("definition")
        .and_then(|value| value.get("available"))
        .and_then(Value::as_bool)
    {
        set.fact(
            "definition_available",
            Value::Bool(definition),
            std::slice::from_ref(&buffer_evidence),
        );
    }
    if let Some(name) = attached_names.first() {
        set.fact("client", Value::String(name.clone()), &attached_ids);
    }
    if attached_names.is_empty() {
        if clients.is_empty() {
            unknown.push(json!({
                "kind": "lsp_server_record_missing",
                "claim": "no language server client is registered; server process existence was not probed",
                "evidence": [buffer_evidence],
            }));
            return false;
        }
        inferred.push(json!({
            "claim": "a language server client is registered but not attached to the target buffer",
            "evidence": client_ids,
        }));
    } else {
        inferred.push(json!({
            "claim": format!("language server client(s) attached to the target buffer: {}", attached_names.join(", ")),
            "evidence": attached_ids,
        }));
    }
    raw.complete
}

fn evaluate_expected(
    expected: &BTreeMap<String, Value>,
    set: &EvidenceSet,
    inferred: &mut Vec<Value>,
) -> (Option<bool>, Vec<String>) {
    if expected.is_empty() {
        return (None, Vec::new());
    }
    let mut mismatches = Vec::new();
    let mut missing = Vec::new();
    for (key, wanted) in expected {
        match set.facts.get(key) {
            Some(actual) if actual == wanted => {}
            Some(actual) => {
                let evidence = set.facts_evidence.get(key).cloned().unwrap_or_default();
                mismatches.push(key.clone());
                inferred.push(json!({
                    "claim": format!("expected {key}={wanted} but observed {actual}"),
                    "evidence": evidence,
                }));
            }
            None => missing.push(key.clone()),
        }
    }
    let all_met = mismatches.is_empty() && missing.is_empty();
    (Some(all_met), missing)
}

fn build_summary(
    snapshot: &Snapshot,
    connection_id: &str,
    diff: Option<Value>,
    revision_invalidated: Option<Value>,
) -> Value {
    let all_refs = snapshot.evidence_refs();
    let total = all_refs.len();
    let first_ref = all_refs.first().cloned();
    let observed: Vec<Value> = snapshot.observed.iter().take(20).cloned().collect();
    let cap_refs = |items: &[Value], limit: usize| -> Vec<Value> {
        items
            .iter()
            .take(limit)
            .map(|item| {
                let mut item = item.clone();
                if let Some(map) = item.as_object_mut()
                    && let Some(Value::Array(refs)) = map.get("evidence").cloned()
                    && refs.len() > 20
                {
                    map.insert("evidence_total".to_string(), json!(refs.len()));
                    map.insert(
                        "evidence".to_string(),
                        Value::Array(refs.into_iter().take(20).collect()),
                    );
                }
                item
            })
            .collect()
    };
    let inferred: Vec<Value> = cap_refs(&snapshot.inferred, 10);
    let unknown: Vec<Value> = cap_refs(&snapshot.unknown, 10);
    let evidence_refs: Vec<String> = all_refs.iter().take(50).cloned().collect();
    let mut truncated = observed.len() < snapshot.observed.len()
        || inferred.len() < snapshot.inferred.len()
        || unknown.len() < snapshot.unknown.len()
        || evidence_refs.len() < total;
    let mut response = json!({
        "status": snapshot.status,
        "revision": snapshot.revision,
        "topic": snapshot.topic,
        "connection_id": connection_id,
        "observed": observed,
        "inferred": inferred,
        "unknown": unknown,
        "evidence_refs": evidence_refs,
        "evidence_total": total,
        "truncated": truncated,
        "next_read": first_ref.map(|id| json!({
            "action": "expand",
            "connection_id": connection_id,
            "revision": snapshot.revision,
            "evidence_id": id,
        })),
    });
    if let Some(diff) = diff {
        response["diff"] = diff;
    }
    if let Some(invalidated) = revision_invalidated {
        response["revision_invalidated"] = invalidated;
    }
    while serde_json::to_vec(&response)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
        > SUMMARY_MAX_BYTES
    {
        let mut changed = false;
        if let Some(array) = response
            .get_mut("evidence_refs")
            .and_then(Value::as_array_mut)
            && array.len() > 1
        {
            array.pop();
            changed = true;
        }
        if !changed
            && let Some(array) = response.get_mut("observed").and_then(Value::as_array_mut)
            && !array.is_empty()
        {
            array.pop();
            changed = true;
        }
        if !changed
            && let Some(array) = response.get_mut("unknown").and_then(Value::as_array_mut)
            && !array.is_empty()
        {
            array.pop();
            changed = true;
        }
        if !changed
            && let Some(array) = response.get_mut("inferred").and_then(Value::as_array_mut)
            && !array.is_empty()
        {
            array.pop();
            changed = true;
        }
        if !changed {
            if let Some(map) = response.as_object_mut() {
                map.insert("observed".to_string(), json!([]));
                map.insert("inferred".to_string(), json!([]));
                map.insert("unknown".to_string(), json!([]));
                map.insert("evidence_refs".to_string(), json!([]));
                map.insert("next_read".to_string(), Value::Null);
            }
            if serde_json::to_vec(&response)
                .map(|bytes| bytes.len())
                .unwrap_or(0)
                > SUMMARY_MAX_BYTES
            {
                response = json!({
                    "status": snapshot.status,
                    "revision": snapshot.revision,
                    "topic": snapshot.topic,
                    "truncated": true,
                    "evidence_total": total,
                    "next_read": null,
                });
            }
            truncated = true;
            break;
        }
        truncated = true;
    }
    if truncated && let Some(map) = response.as_object_mut() {
        map.insert("truncated".to_string(), Value::Bool(true));
        map.insert("evidence_total".to_string(), json!(total));
    }
    response
}

fn page_response(
    cache: &DiagnosisCache,
    snapshot: &Snapshot,
    connection_id: &str,
    offset: usize,
    limit: usize,
) -> Value {
    let total = snapshot.evidence.len();
    let start = offset.min(total);
    let end = (start + limit).min(total);
    let records = snapshot.evidence[start..end].to_vec();
    let refs: Vec<String> = records
        .iter()
        .filter_map(|item| item.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let next_cursor = (end < total).then(|| cache.encode_cursor(&snapshot.revision, end));
    json!({
        "status": snapshot.status,
        "revision": snapshot.revision,
        "topic": snapshot.topic,
        "connection_id": connection_id,
        "evidence": records,
        "evidence_refs": refs,
        "page": {
            "offset": start,
            "limit": limit,
            "returned": end - start,
            "total": total,
            "next_cursor": next_cursor,
        },
        "next_read": next_cursor.map(|cursor| json!({
            "action": "page",
            "connection_id": connection_id,
            "revision": snapshot.revision,
            "cursor": cursor,
        })),
    })
}

fn compute_diff(old: &Snapshot, new: &Snapshot) -> Value {
    let old_ids: BTreeSet<&String> = old.evidence_by_id.keys().collect();
    let new_ids: BTreeSet<&String> = new.evidence_by_id.keys().collect();
    let added: Vec<String> = new_ids
        .difference(&old_ids)
        .map(|id| (*id).clone())
        .collect();
    let removed: Vec<String> = old_ids
        .difference(&new_ids)
        .map(|id| (*id).clone())
        .collect();
    let changed: Vec<String> = old_ids
        .intersection(&new_ids)
        .filter(|id| old.evidence_by_id.get(**id) != new.evidence_by_id.get(**id))
        .map(|id| (*id).clone())
        .collect();
    json!({
        "from_revision": old.revision,
        "to_revision": new.revision,
        "added": added,
        "changed": changed,
        "removed": removed,
    })
}

fn generation_matches(
    server: &NeovimMcpServer,
    connection_id: &str,
    generation: u64,
) -> Result<(), McpError> {
    let pinned = server.get_connection_pinned(connection_id)?;
    if pinned.generation != generation {
        return Err(invalid_request(
            format!("connection {connection_id} generation changed; resample required"),
            json!({
                "error_type": "stale_connection",
                "suggested_action": "resample",
                "connection_id": connection_id,
                "expected_generation": generation,
                "current_generation": pinned.generation,
            }),
        ));
    }
    Ok(())
}

fn lookup_snapshot(
    cache: &DiagnosisCache,
    server: &NeovimMcpServer,
    connection_id: &str,
    revision: &str,
) -> Result<Snapshot, McpError> {
    let Some(snapshot) = cache.get(revision) else {
        return Err(invalid_request(
            "the referenced revision is missing, expired or evicted; run a full sample again",
            json!({
                "error_type": "revision_invalidated",
                "suggested_action": "full_reread",
                "revision": revision,
                "connection_id": connection_id,
            }),
        ));
    };
    if snapshot.session_id != server.debug_session.id() {
        return Err(invalid_request(
            "the referenced revision belongs to another MCP session",
            json!({ "error_type": "revision_invalidated", "suggested_action": "full_reread" }),
        ));
    }
    if snapshot.connection_id != connection_id {
        return Err(invalid_request(
            "the referenced revision belongs to another connection or target",
            json!({ "error_type": "revision_invalidated", "suggested_action": "full_reread" }),
        ));
    }
    generation_matches(server, connection_id, snapshot.generation)?;
    Ok(snapshot)
}

fn context_changed_error(message: impl Into<String>) -> McpError {
    invalid_request(
        message,
        json!({
            "error_type": "context_changed",
            "suggested_action": "resample",
        }),
    )
}

async fn sample(
    server: &NeovimMcpServer,
    req: DiagnoseRequest,
) -> Result<CallToolResult, McpError> {
    let topic = req
        .topic
        .as_deref()
        .ok_or_else(|| invalid_params("topic is required for sample"))?
        .to_string();
    if !TOPICS.contains(&topic.as_str()) {
        return Err(invalid_params(format!(
            "unknown topic '{topic}'; valid topics: {}",
            TOPICS.join(", ")
        )));
    }
    let budget_ms = req.budget_ms.unwrap_or(DEFAULT_BUDGET_MS);
    if budget_ms == 0 || budget_ms > MAX_BUDGET_MS {
        return Err(invalid_params(format!(
            "budget_ms must be between 1 and {MAX_BUDGET_MS}"
        )));
    }
    let detail = req.detail.unwrap_or(DiagnoseDetail::Summary);
    let limit = req
        .limit
        .unwrap_or(DEFAULT_PAGE_LIMIT)
        .clamp(1, MAX_PAGE_LIMIT);
    let target = parse_target(&topic, req.target.as_ref())?;
    let expected = parse_expected(&topic, req.expected.as_ref())?;
    let connection_id = req.connection_id.clone();
    let pinned = server.get_connection_pinned(&connection_id)?;
    let generation = pinned.generation;
    let client = pinned.client.clone();
    let deadline = Instant::now() + Duration::from_millis(budget_ms);
    let context_params = json!({
        "op": "context",
        "buffer": target.buffer,
        "window": target.window,
    });
    let context_result =
        probe_until(client.as_ref(), LUA_DIAGNOSIS, &context_params, deadline).await;
    let mut gaps = Vec::new();
    let context = match context_result {
        Ok((data, _)) => Some(data),
        Err(ProbeFailure::Timeout) => {
            gaps.push(json!({"kind": "timeout", "collector": "context"}));
            None
        }
        Err(error) => return Err(error.into_error()),
    };
    let raw_result = if context.is_some() {
        raw_probe(client.as_ref(), &topic, &target, deadline).await
    } else {
        Ok(RawTopic {
            data: Value::Null,
            extra: Value::Null,
            complete: false,
            gaps: Vec::new(),
        })
    };
    let raw = match raw_result {
        Ok(raw) => raw,
        Err(ProbeFailure::Timeout) => RawTopic {
            data: Value::Null,
            extra: Value::Null,
            complete: false,
            gaps: vec![json!({"kind": "timeout", "collector": topic})],
        },
        Err(error) => return Err(error.into_error()),
    };
    gaps.extend(raw.gaps.clone());

    let mut set = EvidenceSet::new();
    let mut inferred: Vec<Value> = Vec::new();
    let mut unknown: Vec<Value> = Vec::new();
    if let Some(context) = &context {
        context_evidence(&mut set, &target, context);
    }
    let mut complete = context.is_some() && raw.complete;
    let topic_complete = match topic.as_str() {
        "keymap" => build_keymap(&target, &raw, &mut set, &mut inferred, &mut unknown),
        "option" => build_option(&target, &raw, &mut set, &mut inferred, &mut unknown),
        "command" => build_command(&target, &raw, &mut set, &mut inferred, &mut unknown),
        "plugin" => build_plugin(&target, &raw, &mut set, &mut inferred, &mut unknown),
        "autocmd" => {
            let ctx = context.as_ref().unwrap_or(&Value::Null);
            build_autocmd(&target, &raw, ctx, &mut set, &mut inferred, &mut unknown)
        }
        "lsp" => build_lsp(&target, &raw, &mut set, &mut inferred, &mut unknown),
        _ => false,
    };
    complete = complete && topic_complete;
    for gap in gaps {
        unknown.push(json!({
            "kind": "gap",
            "claim": "a collector did not finish within the sampling budget",
            "gap": gap,
            "evidence": [],
        }));
    }

    // Terminal verification: re-read the context and topic fingerprint only
    // while budget remains. No new RPC is sent after the deadline and no
    // automatic retry is attempted.
    if let (Some(context_before), false) = (&context, raw.data.is_null()) {
        if remaining(deadline).is_some() {
            let ctx_verify =
                probe_until(client.as_ref(), LUA_DIAGNOSIS, &context_params, deadline).await;
            match ctx_verify {
                Ok((context_after, _)) => {
                    if !context_matches(context_before, &context_after) {
                        return Err(context_changed_error(
                            "target window, buffer, focus or changedtick changed during sampling; the mixed snapshot was discarded",
                        ));
                    }
                }
                Err(ProbeFailure::Timeout) => {
                    complete = false;
                    unknown.push(json!({
                        "kind": "gap",
                        "claim": "terminal verification did not finish within the sampling budget",
                        "gap": {"kind": "timeout", "collector": "verification_context"},
                        "evidence": [],
                    }));
                }
                Err(ProbeFailure::Error(error)) => return Err(redacted_error(error)),
            }
            if remaining(deadline).is_some() {
                match raw_probe(client.as_ref(), &topic, &target, deadline).await {
                    Ok(raw_after) if !raw_after.data.is_null() => {
                        if raw_after.data != raw.data {
                            return Err(context_changed_error(
                                "registration or value fingerprint changed during sampling; the mixed snapshot was discarded",
                            ));
                        }
                    }
                    Ok(_) | Err(ProbeFailure::Timeout) => {
                        complete = false;
                        unknown.push(json!({
                            "kind": "gap",
                            "claim": "terminal verification did not finish within the sampling budget",
                            "gap": {"kind": "timeout", "collector": "verification_topic"},
                            "evidence": [],
                        }));
                    }
                    Err(ProbeFailure::Error(error)) => return Err(redacted_error(error)),
                }
            } else {
                complete = false;
                unknown.push(json!({
                    "kind": "gap",
                    "claim": "sampling budget expired before terminal verification",
                    "gap": {"kind": "verification_budget_exhausted"},
                    "evidence": [],
                }));
            }
        } else {
            complete = false;
            unknown.push(json!({
                "kind": "gap",
                "claim": "sampling budget expired before terminal verification",
                "gap": {"kind": "verification_budget_exhausted"},
                "evidence": [],
            }));
        }
    }
    generation_matches(server, &connection_id, generation)?;

    let (expected_ok, missing_facts) = evaluate_expected(&expected, &set, &mut inferred);
    if !missing_facts.is_empty() {
        unknown.push(json!({
            "kind": "expected_unverifiable",
            "claim": format!("expected field(s) could not be verified: {}", missing_facts.join(", ")),
            "evidence": [],
        }));
        complete = false;
    }
    let observed_count = set.evidence.len();
    let status = if let Some(ok) = expected_ok {
        if !missing_facts.is_empty() {
            if observed_count > 0 {
                "partial"
            } else {
                "unknown"
            }
        } else if !ok {
            "explained"
        } else if complete {
            "healthy"
        } else if observed_count > 0 {
            "partial"
        } else {
            "unknown"
        }
    } else if complete && observed_count > 0 {
        if inferred.is_empty() {
            "healthy"
        } else {
            "explained"
        }
    } else if observed_count > 0 {
        "partial"
    } else {
        "unknown"
    };

    // Redact before anything enters the cache or leaves the server.
    let mut evidence: Vec<Value> = set
        .evidence
        .iter()
        .map(|item| redact_value(item.clone()))
        .collect();
    let mut by_id = BTreeMap::new();
    for item in &mut evidence {
        if let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_string) {
            by_id.insert(id, item.clone());
        }
    }
    let observed: Vec<Value> = evidence
        .iter()
        .map(|record| {
            json!({
                "id": record.get("id").cloned().unwrap_or(Value::Null),
                "kind": record.get("kind").cloned().unwrap_or(Value::Null),
                "fact": record.get("fact").cloned().unwrap_or(Value::Null),
                "source": record.get("source").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let inferred: Vec<Value> = inferred.into_iter().map(redact_value).collect();
    let unknown: Vec<Value> = unknown.into_iter().map(redact_value).collect();
    let facts: BTreeMap<String, Value> = set
        .facts
        .into_iter()
        .map(|(key, value)| (key, redact_value(value)))
        .collect();
    let mut snapshot = Snapshot {
        revision: String::new(),
        session_id: server.debug_session.id().to_string(),
        connection_id: connection_id.clone(),
        generation,
        topic: topic.clone(),
        target_key: target.canonical.clone(),
        created: Instant::now(),
        status: status.to_string(),
        complete,
        observed,
        inferred,
        unknown,
        evidence,
        evidence_by_id: by_id,
        facts,
        size_bytes: 0,
    };
    let old_valid = req.since_revision.as_deref().and_then(|since| {
        server.diagnosis.get(since).filter(|old| {
            old.session_id == snapshot.session_id
                && old.connection_id == snapshot.connection_id
                && old.generation == snapshot.generation
                && old.topic == snapshot.topic
                && old.target_key == snapshot.target_key
                && old.complete
                && snapshot.complete
        })
    });
    let revision = match server.diagnosis.insert(snapshot.clone()) {
        Ok(revision) => {
            snapshot.revision = revision.clone();
            revision
        }
        Err(message) => {
            let mut response = json!({
                "status": "partial",
                "revision": null,
                "topic": topic,
                "connection_id": connection_id,
                "observed": snapshot.observed,
                "inferred": snapshot.inferred,
                "unknown": snapshot.unknown,
                "evidence_refs": snapshot.evidence_refs(),
                "evidence_total": snapshot.evidence.len(),
                "truncated": true,
                "uncached": true,
                "cache_limit": message,
                "next_read": null,
            });
            if let Some(map) = response.as_object_mut() {
                map.insert("next_read".to_string(), json!({
                    "action": "sample",
                    "connection_id": connection_id,
                    "detail": "summary",
                    "reason": "narrow the target or use a lower detail; the snapshot exceeded the cache limit",
                }));
            }
            return Ok(CallToolResult::success(vec![rmcp::model::Content::json(
                response,
            )?]));
        }
    };
    let (diff, revision_invalidated) = if let Some(since) = req.since_revision.as_deref() {
        if let Some(old) = old_valid {
            (Some(compute_diff(&old, &snapshot)), None)
        } else {
            (
                None,
                Some(json!({
                    "requested": since,
                    "reason": "revision is missing, expired, evicted, partial or belongs to different conditions; a full reread is required",
                    "full_reread_required": true,
                })),
            )
        }
    } else {
        (None, None)
    };
    let response = match detail {
        DiagnoseDetail::Summary => {
            build_summary(&snapshot, &connection_id, diff, revision_invalidated)
        }
        DiagnoseDetail::Normal => {
            let total = snapshot.evidence.len();
            let shown = snapshot
                .evidence
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>();
            let mut response = json!({
                "status": snapshot.status,
                "revision": revision,
                "topic": snapshot.topic,
                "connection_id": connection_id,
                "observed": snapshot.observed,
                "inferred": snapshot.inferred,
                "unknown": snapshot.unknown,
                "evidence_refs": snapshot.evidence_refs(),
                "evidence": shown,
                "evidence_total": total,
                "truncated": total > 10,
                "next_read": if total > 10 {
                    Some(json!({
                        "action": "page",
                        "connection_id": connection_id,
                        "revision": revision,
                        "cursor": server.diagnosis.encode_cursor(&revision, 10),
                    }))
                } else {
                    snapshot.evidence_refs().first().map(|id| json!({
                        "action": "expand",
                        "connection_id": connection_id,
                        "revision": revision,
                        "evidence_id": id,
                    }))
                },
            });
            if let Some(diff) = diff {
                response["diff"] = diff;
            }
            if let Some(invalidated) = revision_invalidated {
                response["revision_invalidated"] = invalidated;
            }
            response
        }
        DiagnoseDetail::Full => {
            let mut response =
                page_response(&server.diagnosis, &snapshot, &connection_id, 0, limit);
            if let Some(map) = response.as_object_mut() {
                map.insert("observed".to_string(), json!(snapshot.observed));
                map.insert("inferred".to_string(), json!(snapshot.inferred));
                map.insert("unknown".to_string(), json!(snapshot.unknown));
                if let Some(diff) = diff {
                    map.insert("diff".to_string(), diff);
                }
                if let Some(invalidated) = revision_invalidated {
                    map.insert("revision_invalidated".to_string(), invalidated);
                }
            }
            response
        }
    };
    Ok(CallToolResult::success(vec![rmcp::model::Content::json(
        response,
    )?]))
}

fn expand(server: &NeovimMcpServer, req: DiagnoseRequest) -> Result<CallToolResult, McpError> {
    let revision = req
        .revision
        .as_deref()
        .ok_or_else(|| invalid_params("revision is required for expand"))?;
    let evidence_id = req
        .evidence_id
        .as_deref()
        .ok_or_else(|| invalid_params("evidence_id is required for expand"))?;
    let snapshot = lookup_snapshot(&server.diagnosis, server, &req.connection_id, revision)?;
    let Some(record) = snapshot.evidence_by_id.get(evidence_id).cloned() else {
        return Err(invalid_params(format!(
            "unknown evidence id '{evidence_id}' for revision {revision}"
        )));
    };
    let response = json!({
        "status": snapshot.status,
        "revision": snapshot.revision,
        "topic": snapshot.topic,
        "connection_id": req.connection_id,
        "evidence": record,
        "evidence_refs": [evidence_id],
        "next_read": null,
    });
    Ok(CallToolResult::success(vec![rmcp::model::Content::json(
        response,
    )?]))
}

fn page(server: &NeovimMcpServer, req: DiagnoseRequest) -> Result<CallToolResult, McpError> {
    let revision = req
        .revision
        .as_deref()
        .ok_or_else(|| invalid_params("revision is required for page"))?;
    let cursor = req
        .cursor
        .as_deref()
        .ok_or_else(|| invalid_params("cursor is required for page"))?;
    let snapshot = lookup_snapshot(&server.diagnosis, server, &req.connection_id, revision)?;
    let Some(offset) = server.diagnosis.decode_cursor(revision, cursor) else {
        return Err(invalid_params(
            "cursor is forged, malformed or belongs to a different revision",
        ));
    };
    let limit = req
        .limit
        .unwrap_or(DEFAULT_PAGE_LIMIT)
        .clamp(1, MAX_PAGE_LIMIT);
    let response = page_response(
        &server.diagnosis,
        &snapshot,
        &req.connection_id,
        offset,
        limit,
    );
    Ok(CallToolResult::success(vec![rmcp::model::Content::json(
        response,
    )?]))
}

pub async fn handle_diagnose(
    server: &NeovimMcpServer,
    req: DiagnoseRequest,
) -> Result<CallToolResult, McpError> {
    let encoded = serde_json::to_vec(&req).unwrap_or_default();
    if encoded.len() > MAX_INPUT_BYTES {
        return Err(invalid_params(format!(
            "diagnose input is {} bytes; maximum is {MAX_INPUT_BYTES} bytes",
            encoded.len()
        )));
    }
    match req.action.unwrap_or(DiagnoseAction::Sample) {
        DiagnoseAction::Sample => sample(server, req).await,
        DiagnoseAction::Expand => expand(server, req),
        DiagnoseAction::Page => page(server, req),
    }
}

#[tool_router(router = diagnosis_tool_router, vis = "pub")]
impl NeovimMcpServer {
    #[tool(
        name = "diagnose",
        description = "Read-only: explain a keymap, option, command, plugin, autocmd or LSP question for a fixed target with stable evidence ids, bounded summary, expandable evidence, paged full snapshots and revision diffs. It never runs callbacks, plugin setup, health checks, arbitrary Lua expressions or repairs; context changes and stale connections discard mixed snapshots",
        output_schema = crate::server::debug::structured_output_schema(),
        annotations(title = "Diagnose", read_only_hint = true)
    )]
    pub async fn diagnose(
        &self,
        Parameters(request): Parameters<DiagnoseRequest>,
    ) -> Result<CallToolResult, McpError> {
        handle_diagnose(self, request).await
    }
}

pub fn build_diagnosis_tool_router() -> ToolRouter<NeovimMcpServer> {
    NeovimMcpServer::diagnosis_tool_router()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(connection_id: &str, created: Instant) -> Snapshot {
        Snapshot {
            revision: String::new(),
            session_id: "session".to_string(),
            connection_id: connection_id.to_string(),
            generation: 1,
            topic: "keymap".to_string(),
            target_key: "{}".to_string(),
            created,
            status: "healthy".to_string(),
            complete: true,
            observed: Vec::new(),
            inferred: Vec::new(),
            unknown: Vec::new(),
            evidence: Vec::new(),
            evidence_by_id: BTreeMap::new(),
            facts: BTreeMap::new(),
            size_bytes: 0,
        }
    }

    #[test]
    fn cache_enforces_version_capacity_and_ttl() {
        let cache = DiagnosisCache::new();
        let now = Instant::now();
        let mut revisions = Vec::new();
        for index in 0..33 {
            revisions.push(cache.insert(snapshot(&format!("c{index}"), now)).unwrap());
        }
        assert!(
            cache.get(&revisions[0]).is_none(),
            "oldest revision must be evicted"
        );
        assert!(cache.get(&revisions[32]).is_some());
        assert!(cache.usage().0 <= MAX_VERSIONS);

        let expired = cache
            .insert(snapshot(
                "expired",
                now - CACHE_TTL - Duration::from_secs(1),
            ))
            .unwrap();
        assert!(
            cache.get(&expired).is_none(),
            "expired revision must be pruned"
        );

        let mut huge = snapshot("huge", now);
        huge.observed = vec![json!({"blob": "x".repeat(MAX_CACHE_BYTES + 1)})];
        assert!(
            cache.insert(huge).is_err(),
            "oversized snapshot must not enter the cache"
        );
    }

    #[test]
    fn cursor_is_bound_to_revision_and_offset() {
        let cache = DiagnosisCache::new();
        let cursor = cache.encode_cursor("rev-r1", 50);
        assert_eq!(cache.decode_cursor("rev-r1", &cursor), Some(50));
        assert!(cache.decode_cursor("rev-r2", &cursor).is_none());
        let forged = cursor.replacen('0', "1", 1);
        assert!(cache.decode_cursor("rev-r1", &forged).is_none());
    }
}
