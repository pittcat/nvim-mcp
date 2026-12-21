//! Session-scoped, consent-gated live capture (KTD2, KTD3, R1, R6, R7).
//!
//! A capture session binds one MCP session, one connection generation and one
//! target process. The target side reserves a single active capture owner
//! atomically before the local confirmation prompt is shown; the reservation
//! is released on denial, timeout, activation failure, stop, revocation,
//! connection replacement or session shutdown.
//!
//! Stopping and revocation are deliberately different states: a normal stop
//! (or natural capture deadline) freezes the already collected copy for a
//! bounded read-only window, while revocation, authorization expiry,
//! disconnect, session destruction or target replacement refuses reads and
//! clears the copy immediately.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};

use rmcp::{ErrorData as McpError, model::CallToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;

use crate::neovim::ui::UiRuntime;
use crate::server::core::{NeovimMcpServer, SharedNeovimClient, identity_scope_for};

use super::breakpoint::{BreakpointStore, stored_source_changed};
use super::live::{
    DedicatedClient, LiveDenied, existing_ui_size, identity_matches_original, plugin_call,
    plugin_call_shared, probe_identity_dedicated, resolve_target,
};
use super::replay::{StoredDraft, build_replay_draft};
use super::session::ConnectionRef;
use super::source::{SourceRegistry, calls_filters_configured};
use super::timeline::{
    DEFAULT_READ_LIMIT, DEFAULT_WAIT_MS, MAX_READ_LIMIT, MAX_WAIT_MS, ReadFilter, Timeline,
    TimelineError, compact_summary, normalize_wait_until,
};
use super::{envelope, now_rfc3339, tool_result};

/// Default capture duration (2 minutes).
pub const DEFAULT_CAPTURE_MS: u64 = 120_000;
/// Maximum capture duration (5 minutes).
pub const MAX_CAPTURE_MS: u64 = 300_000;
/// Maximum read-only window after a normal stop or natural capture end.
pub const READ_GRACE_MS: u64 = 60_000;
/// Default time allowed for the local confirmation prompt.
pub const DEFAULT_APPROVAL_TIMEOUT_MS: u64 = 30_000;
/// Maximum time allowed for the local confirmation prompt.
pub const MAX_APPROVAL_TIMEOUT_MS: u64 = 120_000;

fn random_token(prefix: &str, seed: &str) -> String {
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let hash = blake3::hash(format!("{seed}:{nanos}:{counter}").as_bytes());
    format!("{prefix}-{}", &hash.to_hex()[..12])
}

/// Explicit capture scopes. Basic observation is limited to `events` and
/// `errors`; UI frames, approved input mappings, function calls and variable
/// snapshots are only collected when requested and granted explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureScope {
    #[serde(alias = "observe")]
    Ui,
    Events,
    Errors,
    Keys,
    Calls,
    Variables,
}

impl CaptureScope {
    pub const BASIC: [CaptureScope; 2] = [CaptureScope::Events, CaptureScope::Errors];

    pub fn as_str(self) -> &'static str {
        match self {
            CaptureScope::Ui => "ui",
            CaptureScope::Events => "events",
            CaptureScope::Errors => "errors",
            CaptureScope::Keys => "keys",
            CaptureScope::Calls => "calls",
            CaptureScope::Variables => "variables",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ui" | "observe" => Some(CaptureScope::Ui),
            "events" => Some(CaptureScope::Events),
            "errors" => Some(CaptureScope::Errors),
            "keys" => Some(CaptureScope::Keys),
            "calls" => Some(CaptureScope::Calls),
            "variables" | "snapshots" => Some(CaptureScope::Variables),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DebugSessionAction {
    Start,
    Status,
    Stop,
    Clear,
    Wait,
    Mark,
    Read,
    Draft,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DebugSessionRequest {
    pub action: DebugSessionAction,
    /// Connection to observe; required when more than one instance matches.
    pub connection_id: Option<String>,
    /// Explicit target address (socket path or TCP address); ambiguous targets are refused.
    pub target: Option<String>,
    /// Capture scopes: events and errors by default; ui, keys, calls and variables must be explicit.
    pub capture: Option<Vec<CaptureScope>>,
    /// Capture duration in milliseconds (default 120000, maximum 300000).
    pub duration_ms: Option<u64>,
    /// Time allowed for the local confirmation prompt (default 30000, maximum 120000).
    #[serde(default, alias = "confirm_timeout_ms")]
    pub approval_timeout_ms: Option<u64>,
    /// Session identifier returned by `start`.
    pub session_id: Option<String>,
    /// Optional collection filters; stored with the session and bound to cursors.
    #[serde(default)]
    pub filters: Option<Value>,
    /// Opaque cursor returned by a previous `read`; bound to session, filter and upper bound.
    pub cursor: Option<String>,
    /// Event receive sequence whose context should be returned by `read`.
    pub around_event: Option<u64>,
    /// Records per read page (default 50, maximum 100, also bounded by 64 KiB).
    pub limit: Option<usize>,
    /// Only wait for marker/error/hit events with receive sequence greater than this cursor.
    pub after: Option<u64>,
    /// Wait rules: marker, error, hit or any (default marker and error).
    pub until: Option<Vec<String>>,
    /// Wait timeout in milliseconds (default 30000, maximum 120000).
    pub timeout_ms: Option<u64>,
    /// Label stored with an Agent marker.
    #[serde(default, alias = "message")]
    pub label: Option<String>,
    /// Optional draft range start receive sequence (default 0)
    #[serde(default, alias = "start_seq")]
    pub from_seq: Option<u64>,
    /// Optional draft range end receive sequence inclusive (default latest)
    #[serde(default, alias = "end_seq")]
    pub to_seq: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureState {
    Recording,
    Frozen,
    Closed,
}

impl CaptureState {
    fn as_str(self) -> &'static str {
        match self {
            CaptureState::Recording => "recording",
            CaptureState::Frozen => "frozen",
            CaptureState::Closed => "closed",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct CaptureCleanup {
    /// `confirmed`, `pending` or `failed`.
    status: String,
    target_released: bool,
    owned_ui_attached: bool,
    ui_detached: bool,
    dedicated_closed: bool,
    target_preserved: bool,
    detail: Option<String>,
    confirmed_at: String,
}

impl CaptureCleanup {
    fn pending(detail: impl Into<String>) -> Self {
        Self {
            status: "pending".to_string(),
            target_released: false,
            owned_ui_attached: false,
            ui_detached: true,
            dedicated_closed: false,
            target_preserved: true,
            detail: Some(detail.into()),
            confirmed_at: now_rfc3339(),
        }
    }
}

struct RecordingInner {
    state: CaptureState,
    read_deadline: Option<Instant>,
    cleanup: Option<CaptureCleanup>,
    reason: Option<String>,
    cleared: bool,
    release_attempted: bool,
    timeline: Timeline,
    next_source_seq: u64,
    target_dropped: Value,
    target_losses: Vec<Value>,
    last_target_dropped_total: u64,
    ui_frames: BTreeMap<String, Value>,
    ui_frame_counter: u64,
    gaps: Vec<Value>,
    coverage: Option<Value>,
    queue: Option<Value>,
}

impl RecordingInner {
    fn clear_data(&mut self) {
        self.timeline.clear();
        self.gaps.clear();
        self.target_losses.clear();
        self.ui_frames.clear();
        self.last_target_dropped_total = 0;
    }

    fn expire_read_window(&mut self, now: Instant) -> bool {
        if self.state == CaptureState::Frozen
            && self.read_deadline.is_some_and(|deadline| now >= deadline)
        {
            self.state = CaptureState::Closed;
            self.reason = Some("read deadline reached".to_string());
            self.cleared = true;
            self.clear_data();
            self.read_deadline = None;
            true
        } else {
            false
        }
    }

    fn summary(&self) -> Value {
        let mut summary = self.timeline.summary();
        if let Some(map) = summary.as_object_mut() {
            map.insert("last_source_seq".to_string(), json!(self.next_source_seq));
            map.insert("target_dropped".to_string(), self.target_dropped.clone());
            map.insert("gaps".to_string(), json!(self.gaps));
            map.insert("coverage".to_string(), json!(self.coverage));
            map.insert("queue".to_string(), json!(self.queue));
        }
        compact_summary(summary)
    }
}

pub struct RecordingSession {
    pub id: String,
    pub handle_id: String,
    pub mcp_session_id: String,
    pub connection: ConnectionRef,
    pub target: String,
    pub identity: crate::neovim::InstanceIdentity,
    pub scopes: Vec<CaptureScope>,
    pub capabilities: Value,
    pub created_at: String,
    pub expires_at: String,
    pub duration_ms: u64,
    pub filters: Option<Value>,
    capture_deadline: Instant,
    authorization_deadline: Instant,
    pub dedicated: Arc<DedicatedClient>,
    pub ui: StdMutex<Option<Arc<UiRuntime>>>,
    pub ui_attached: AtomicBool,
    sources: StdMutex<SourceRegistry>,
    pub(crate) breakpoints: StdMutex<BreakpointStore>,
    pub(crate) stack_store: StdMutex<Option<Value>>,
    pub(crate) drafts: StdMutex<BTreeMap<String, StoredDraft>>,
    changes: tokio::sync::watch::Sender<u64>,
    inner: AsyncMutex<RecordingInner>,
    invalidated: AtomicBool,
    invalidate_reason: StdMutex<Option<String>>,
    invalidate_code: StdMutex<Option<&'static str>>,
}

impl RecordingSession {
    fn enrich_source_entry(&self, entry: &mut Value) {
        self.sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .enrich_entry(entry);
    }

    fn source_summary(&self) -> Value {
        self.sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .summary()
    }

    pub(crate) fn clear_stack_cache(&self) {
        *self
            .stack_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Drop every retained evidence cache on close/expiry. Only minimal closed
    /// session metadata may survive for status and idempotent cleanup receipts.
    pub(crate) fn clear_retained_caches(&self) {
        *self
            .stack_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.drafts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let runtime = self
            .ui
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(runtime) = runtime {
            runtime.cancel_waits();
            runtime.close();
        }
    }

    pub(crate) fn mark_hit_source_changed(&self, hit_id: &str) {
        let mut store = self
            .breakpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if store.source_changed_hits.len() >= 256
            && let Some(first) = store.source_changed_hits.iter().next().cloned()
        {
            store.source_changed_hits.remove(&first);
        }
        store.source_changed_hits.insert(hit_id.to_string());
    }

    pub(crate) fn hit_source_changed(&self, hit_id: &str) -> bool {
        self.breakpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .source_changed_hits
            .contains(hit_id)
    }

    pub(crate) fn breakpoint_source_changed(&self, breakpoint_id: &str) -> bool {
        let mut store = self
            .breakpoints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stored) = store.entries.get(breakpoint_id) else {
            return false;
        };
        if stored_source_changed(stored) {
            store.entries.remove(breakpoint_id);
            true
        } else {
            false
        }
    }

    pub(crate) fn source_baseline_check(&self, file: &std::path::Path) -> Option<bool> {
        self.sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .baseline_check(file)
    }

    pub fn scope_names(&self) -> Vec<&'static str> {
        self.scopes.iter().map(|scope| scope.as_str()).collect()
    }

    pub fn is_invalidated(&self) -> bool {
        self.invalidated.load(Ordering::SeqCst)
    }

    /// Non-blocking authorization boundary check used by derived jobs.
    pub(crate) fn authorization_boundary(&self) -> Result<(), &'static str> {
        if self.is_invalidated() {
            return Err(self
                .invalidate_reason()
                .map(|(_, code)| code)
                .unwrap_or("authorization_invalidated"));
        }
        match self.inner.try_lock() {
            Ok(inner) => {
                if inner.state == CaptureState::Closed || inner.cleared {
                    return Err("session_closed");
                }
                if inner
                    .read_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    return Err("authorization_expired");
                }
                Ok(())
            }
            Err(_) => Ok(()),
        }
    }

    pub fn invalidate_reason(&self) -> Option<(String, &'static str)> {
        let reason = self
            .invalidate_reason
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let code = self
            .invalidate_code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or("authorization_invalidated");
        Some((reason, code))
    }

    /// Synchronously stop new reads and wake waiters. Target cleanup is
    /// spawned on the current runtime when one is available.
    pub fn mark_invalidated(&self, reason: impl Into<String>, code: &'static str) -> bool {
        self.clear_stack_cache();
        self.drafts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let first = !self.invalidated.swap(true, Ordering::SeqCst);
        if first {
            let reason = reason.into();
            *self
                .invalidate_reason
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason);
            *self
                .invalidate_code
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(code);
            self.notify();
        }
        first
    }

    fn notify(&self) {
        self.changes
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    fn authorization_deadline(&self) -> Instant {
        self.authorization_deadline
    }

    fn describe_state(&self, inner: &RecordingInner, now: Instant) -> Value {
        let read_deadline_remaining = inner
            .read_deadline
            .map(|deadline| deadline.saturating_duration_since(now).as_millis() as u64);
        let retained_until = inner.read_deadline.map(|deadline| {
            let remaining = deadline.saturating_duration_since(now);
            (chrono::Utc::now() + chrono::Duration::milliseconds(remaining.as_millis() as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        });
        json!({
            "session_id": self.id,
            "handle_id": self.handle_id,
            "mcp_session_id": self.mcp_session_id,
            "state": inner.state.as_str(),
            "cleared": inner.cleared,
            "reason": inner.reason,
            "scopes": self.scope_names(),
            "duration_ms": self.duration_ms,
            "target": {
                "connection_id": self.connection.connection_id,
                "generation": self.connection.generation,
                "address": self.target,
                "identity": self.identity,
            },
            "created_at": self.created_at,
            "expires_at": self.expires_at,
            "retained_until": retained_until,
            "read_deadline_remaining_ms": read_deadline_remaining,
            "read_grace_ms": READ_GRACE_MS,
            "no_implicit_renewal": true,
            "filters": self.filters,
            "capabilities": self.capabilities,
            "cleanup": inner.cleanup,
            "captured": inner.summary(),
            "ui": self.describe_ui(inner),
            "sources": self.source_summary(),
        })
    }
}

impl RecordingSession {
    /// Copy the latest complete UI frame into a bounded, deduplicated snapshot
    /// tied to a receive-sequence anchor. Later screen changes never mutate an
    /// already stored copy.
    fn capture_ui_frame(&self, inner: &mut RecordingInner, anchor: u64) -> Option<String> {
        if !self.scopes.contains(&CaptureScope::Ui)
            || inner.state == CaptureState::Closed
            || inner.cleared
        {
            return None;
        }
        let runtime = self
            .ui
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let frame = runtime.latest().ok()?;
        let frame_id = frame.frame_id.clone();
        let frame_seq = frame.seq;
        for (id, stored) in &inner.ui_frames {
            if stored.get("frame_id").and_then(Value::as_str) == Some(frame_id.as_str())
                && stored.get("seq").and_then(Value::as_u64) == Some(frame_seq)
            {
                return Some(id.clone());
            }
        }
        let mut lines = Vec::new();
        let mut bytes = 0usize;
        let mut lines_truncated = false;
        for line in frame.lines.iter().take(200) {
            let text: String = line.chars().take(512).collect();
            bytes += text.len() + 8;
            if bytes > 32 * 1024 {
                lines_truncated = true;
                break;
            }
            lines.push(Value::String(text));
        }
        if frame.lines.len() > lines.len() {
            lines_truncated = true;
        }
        inner.ui_frame_counter += 1;
        let id = format!("ui-{:06}", inner.ui_frame_counter);
        let value = json!({
            "ui_frame_id": id,
            "frame_id": frame_id,
            "seq": frame_seq,
            "captured_after_receive_seq": anchor,
            "width": frame.width,
            "height": frame.height,
            "mode": frame.mode,
            "cursor": { "row": frame.cursor.row, "col": frame.cursor.col },
            "lines": lines,
            "lines_truncated": lines_truncated,
            "source": "dedicated_capture_ui",
            "trusted": true,
        });
        inner.ui_frames.insert(id.clone(), value);
        while inner.ui_frames.len() > 32 {
            let Some(first) = inner.ui_frames.keys().next().cloned() else {
                break;
            };
            inner.ui_frames.remove(&first);
        }
        Some(id)
    }

    fn describe_ui(&self, inner: &RecordingInner) -> Value {
        if !self.scopes.contains(&CaptureScope::Ui)
            || inner.state == CaptureState::Closed
            || inner.cleared
        {
            return Value::Null;
        }
        let runtime = self
            .ui
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(runtime) = runtime else {
            return Value::Null;
        };
        match runtime.latest() {
            Ok(frame) => json!({
                "attached": self.ui_attached.load(Ordering::SeqCst),
                "frame_id": frame.frame_id,
                "seq": frame.seq,
                "width": frame.width,
                "height": frame.height,
                "mode": frame.mode,
                "cursor": { "row": frame.cursor.row, "col": frame.cursor.col },
                "lines": frame.lines,
            }),
            Err(_) => json!({
                "attached": self.ui_attached.load(Ordering::SeqCst),
                "frame_id": null,
                "lines": [],
            }),
        }
    }
}

impl RecordingSession {
    /// Return the frozen snapshot for one hit. Active sessions consult the
    /// target runtime; frozen sessions use the copy synced before release.
    pub(crate) async fn fetch_hit(&self, hit_id: &str) -> Result<Value, McpError> {
        if self.is_invalidated() {
            let (reason, code) = self.invalidate_reason().unwrap_or_else(|| {
                (
                    "capture authorization is no longer valid".to_string(),
                    "authorization_invalidated",
                )
            });
            return Err(denied(
                code,
                reason,
                json!({
                    "session_id": self.id,
                    "handle_id": self.handle_id,
                    "hit_id": hit_id,
                }),
            ));
        }
        let state = {
            let inner = self.inner.lock().await;
            if inner.state == CaptureState::Closed || inner.cleared {
                return Err(denied(
                    "session_closed",
                    "this capture session is closed or was cleared and cannot be read",
                    json!({
                        "session_id": self.id,
                        "hit_id": hit_id,
                    }),
                ));
            }
            inner.state
        };
        if state == CaptureState::Recording {
            let result = plugin_call(
                &self.dedicated,
                "capture_hit_get",
                vec![json!(self.handle_id), json!(hit_id)],
                Duration::from_millis(800),
            )
            .await;
            return match result {
                Ok(value) => {
                    let hit = value.get("hit").cloned().ok_or_else(|| {
                        denied(
                            "invalid_hit",
                            "the target did not return a frozen hit snapshot",
                            json!({ "session_id": self.id, "hit_id": hit_id }),
                        )
                    })?;
                    let breakpoint_id = hit
                        .get("breakpoint_id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if self.hit_source_changed(hit_id) {
                        return Err(denied(
                            "source_changed",
                            "the breakpoint source changed after binding; this hit snapshot was discarded",
                            json!({
                                "session_id": self.id,
                                "hit_id": hit_id,
                                "source_changed": true,
                            }),
                        ));
                    }
                    if let Some(breakpoint_id) = breakpoint_id
                        && self.breakpoint_source_changed(&breakpoint_id)
                    {
                        self.clear_stack_cache();
                        let _ = plugin_call(
                            &self.dedicated,
                            "capture_breakpoint_remove",
                            vec![json!(self.handle_id), json!(breakpoint_id)],
                            Duration::from_millis(500),
                        )
                        .await;
                        return Err(denied(
                            "source_changed",
                            "the breakpoint source changed after binding; this hit snapshot was discarded",
                            json!({
                                "session_id": self.id,
                                "hit_id": hit_id,
                                "breakpoint_id": breakpoint_id,
                                "source_changed": true,
                            }),
                        ));
                    }
                    Ok(hit)
                }
                Err(error) => Err(denied(
                    error.code,
                    error.message,
                    json!({
                        "session_id": self.id,
                        "handle_id": self.handle_id,
                        "hit_id": hit_id,
                    }),
                )),
            };
        }
        // Frozen copy.
        let dump = self
            .stack_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(dump) = dump else {
            return Err(denied(
                "hit_not_available",
                "no frozen stack snapshot is retained for this session",
                json!({ "session_id": self.id, "hit_id": hit_id }),
            ));
        };
        if let Some(hit) = dump.get("hits").and_then(|hits| hits.get(hit_id)).cloned() {
            if self.hit_source_changed(hit_id) {
                return Err(denied(
                    "source_changed",
                    "the breakpoint source changed after binding; this frozen hit was discarded",
                    json!({
                        "session_id": self.id,
                        "hit_id": hit_id,
                        "source_changed": true,
                    }),
                ));
            }
            let breakpoint_id = hit
                .get("breakpoint_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(breakpoint_id) = breakpoint_id
                && self.breakpoint_source_changed(&breakpoint_id)
            {
                self.clear_stack_cache();
                return Err(denied(
                    "source_changed",
                    "the breakpoint source changed after binding; this frozen hit was discarded",
                    json!({
                        "session_id": self.id,
                        "hit_id": hit_id,
                        "breakpoint_id": breakpoint_id,
                        "source_changed": true,
                    }),
                ));
            }
            return Ok(hit);
        }
        if dump
            .get("evicted")
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(hit_id)))
        {
            return Err(denied(
                "hit_evicted",
                "this hit was evicted by the bounded hit store",
                json!({ "session_id": self.id, "hit_id": hit_id }),
            ));
        }
        Err(denied(
            "invalid_hit",
            "unknown hit id for this capture session",
            json!({ "session_id": self.id, "hit_id": hit_id }),
        ))
    }
}

/// Copy all retained hit snapshots into the Rust session before the dedicated
/// channel is closed, so frozen debug_stack reads do not need the target.
async fn freeze_stack_snapshots(session: &RecordingSession) {
    if !session.scopes.contains(&CaptureScope::Variables)
        || session.is_invalidated()
        || session
            .stack_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    {
        return;
    }
    let result = plugin_call(
        &session.dedicated,
        "capture_hit_dump",
        vec![json!(session.handle_id)],
        Duration::from_millis(800),
    )
    .await;
    if let Ok(mut value) = result {
        let mut changed = Vec::new();
        if let Some(hits) = value.get_mut("hits").and_then(Value::as_object_mut) {
            let ids: Vec<String> = hits.keys().cloned().collect();
            for id in ids {
                let breakpoint_id = hits
                    .get(&id)
                    .and_then(|hit| hit.get("breakpoint_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(breakpoint_id) = breakpoint_id
                    && session.breakpoint_source_changed(&breakpoint_id)
                {
                    hits.remove(&id);
                    changed.push(breakpoint_id);
                }
            }
        }
        for breakpoint_id in changed {
            let _ = plugin_call(
                &session.dedicated,
                "capture_breakpoint_remove",
                vec![json!(session.handle_id), json!(breakpoint_id)],
                Duration::from_millis(500),
            )
            .await;
        }
        *session
            .stack_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value);
    }
}

/// Release target-side collectors and the dedicated channel. A missing or
/// late receipt is reported as `pending`, never as success (KTD3).
async fn release_target(session: &RecordingSession, reason: &str) -> CaptureCleanup {
    freeze_stack_snapshots(session).await;
    let mut cleanup = CaptureCleanup::pending("target cleanup was not attempted");
    let was_attached = session.ui_attached.swap(false, Ordering::SeqCst);
    cleanup.owned_ui_attached = was_attached;
    let mut ui_detached = true;
    if was_attached {
        match timeout(Duration::from_secs(1), session.dedicated.ui_detach()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                ui_detached = false;
                cleanup.detail = Some(format!("owned UI detach failed: {error}"));
            }
            Err(_) => {
                ui_detached = false;
                cleanup.detail = Some("owned UI detach timed out".to_string());
            }
        }
    }
    let runtime = session
        .ui
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(runtime) = runtime {
        runtime.cancel_waits();
        runtime.close();
    }
    cleanup.ui_detached = ui_detached;
    let result = plugin_call(
        &session.dedicated,
        "capture_release",
        vec![json!(session.handle_id), json!(reason)],
        Duration::from_millis(1000),
    )
    .await;
    match result {
        Ok(value) => {
            let released = value
                .get("released")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            cleanup.target_released = released;
            if released {
                cleanup.status = "confirmed".to_string();
                cleanup.detail = None;
            } else {
                // The owner may already have been released by its local
                // deadline or a local revoke; check rather than assume.
                match plugin_call(
                    &session.dedicated,
                    "capture_status",
                    vec![json!(session.handle_id)],
                    Duration::from_millis(800),
                )
                .await
                {
                    Ok(status) => {
                        let active = status
                            .get("owner")
                            .and_then(|owner| owner.get("state"))
                            .and_then(Value::as_str)
                            .is_some_and(|state| {
                                state == "active" || state == "pending" || state == "stopped"
                            });
                        if active {
                            cleanup.status = "failed".to_string();
                            cleanup.detail =
                                Some("target still reports an active capture owner".to_string());
                        } else {
                            cleanup.target_released = true;
                            cleanup.status = "confirmed".to_string();
                            cleanup.detail = Some("target reported no active owner".to_string());
                        }
                    }
                    Err(error) => {
                        cleanup.status = "pending".to_string();
                        cleanup.detail = Some(format!(
                            "target cleanup receipt could not be verified: {}",
                            error.message
                        ));
                    }
                }
            }
        }
        Err(error) => {
            cleanup.status = if error.code == "target_rpc_failed" {
                "pending".to_string()
            } else {
                "failed".to_string()
            };
            cleanup.detail = Some(format!("target release failed: {}", error.message));
        }
    }
    if !ui_detached && cleanup.status == "confirmed" {
        cleanup.status = "pending".to_string();
    }
    match session.dedicated.disconnect().await {
        Ok(_) => cleanup.dedicated_closed = true,
        Err(error) => {
            if cleanup.detail.is_none() {
                cleanup.detail = Some(format!("dedicated channel close failed: {error}"));
            }
            if cleanup.status == "confirmed" {
                cleanup.status = "pending".to_string();
            }
        }
    }
    session.dedicated.clear_caches().await;
    cleanup.confirmed_at = now_rfc3339();
    cleanup
}

/// Finalize a recording after synchronous invalidation (revocation, session
/// drop, connection replacement). Idempotent: the first caller performs
/// target cleanup, later callers observe the stored report.
pub(crate) async fn finalize_invalidated(session: &Arc<RecordingSession>) {
    let mut inner = session.inner.lock().await;
    if inner.state == CaptureState::Closed && inner.cleanup.is_some() {
        return;
    }
    let (reason, _code) = session.invalidate_reason().unwrap_or_else(|| {
        (
            "authorization invalidated".to_string(),
            "authorization_invalidated",
        )
    });
    inner.state = CaptureState::Closed;
    inner.read_deadline = None;
    inner.reason = Some(reason.clone());
    inner.cleared = true;
    inner.clear_data();
    if !inner.release_attempted {
        inner.release_attempted = true;
        inner.cleanup = Some(release_target(session, &reason).await);
    } else if inner.cleanup.is_none() {
        inner.cleanup = Some(CaptureCleanup::pending(
            "cleanup receipt was not observed before invalidation",
        ));
    }
}

/// Invalidate one recording and spawn its asynchronous target cleanup.
pub fn invalidate_recording(
    session: &Arc<RecordingSession>,
    reason: impl Into<String>,
    code: &'static str,
) {
    let reason = reason.into();
    if !session.mark_invalidated(reason, code) {
        return;
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let session = Arc::clone(session);
        handle.spawn(async move {
            finalize_invalidated(&session).await;
        });
    }
}

/// Invalidate every recording in this MCP session.
pub fn invalidate_all_recordings(
    recordings: &dashmap::DashMap<String, Arc<RecordingSession>>,
    reason: &str,
) -> Vec<String> {
    let mut invalidated = Vec::new();
    for entry in recordings.iter() {
        let session = entry.value();
        invalidated.push(session.id.clone());
        invalidate_recording(session, reason, "authorization_revoked");
    }
    invalidated
}

pub(crate) fn denied(code: &'static str, message: impl Into<String>, data: Value) -> McpError {
    let message = message.into();
    let mut payload = json!({ "error_type": code, "message": message });
    if let (Some(map), Value::Object(extra)) = (payload.as_object_mut(), data) {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    McpError::invalid_request(message, Some(payload))
}

fn normalize_scopes(capture: Option<Vec<CaptureScope>>) -> Vec<CaptureScope> {
    let mut scopes = match capture {
        None => CaptureScope::BASIC.to_vec(),
        Some(list) if list.is_empty() => CaptureScope::BASIC.to_vec(),
        Some(list) => list,
    };
    scopes.sort_by_key(|scope| scope.as_str());
    scopes.dedup();
    scopes
}

fn capability_enabled(capabilities: &Value, scope: CaptureScope) -> bool {
    match scope {
        // Basic session support is verified by the reservation method itself.
        CaptureScope::Events | CaptureScope::Errors => capabilities
            .get(scope.as_str())
            .and_then(Value::as_bool)
            .unwrap_or(true),
        _ => capabilities
            .get(scope.as_str())
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

pub(crate) fn session_by_id(
    server: &NeovimMcpServer,
    session_id: &str,
) -> Result<Arc<RecordingSession>, McpError> {
    server.debug_session.recording(session_id).ok_or_else(|| {
        denied(
            "unknown_session",
            format!("unknown or released capture session: {session_id}"),
            json!({ "session_id": session_id }),
        )
    })
}

/// Refresh a session against target state and require it to be recording.
pub(crate) async fn prepare_recording(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
) -> Result<(), McpError> {
    let mut inner = session.inner.lock().await;
    refresh_session(server, session, &mut inner).await?;
    if inner.state != CaptureState::Recording || inner.cleared || inner.release_attempted {
        return Err(denied(
            "session_not_recording",
            "this capture session is not recording",
            json!({
                "session_id": session.id,
                "handle_id": session.handle_id,
                "state": inner.state.as_str(),
            }),
        ));
    }
    Ok(())
}

/// Refresh a session before a frozen-stack read; active, frozen and closed
/// states are distinguished and revocation refuses cached evidence.
pub(crate) async fn prepare_stack_read(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
) -> Result<(), McpError> {
    let mut inner = session.inner.lock().await;
    refresh_session(server, session, &mut inner).await?;
    if inner.state == CaptureState::Closed || inner.cleared {
        let expired = inner
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("read deadline"));
        let (code, message) = if expired {
            (
                "authorization_expired",
                "the read-only window for this capture session has expired",
            )
        } else {
            (
                "session_closed",
                "this capture session is closed or was cleared and cannot be read",
            )
        };
        return Err(denied(
            code,
            message,
            json!({
                "session_id": session.id,
                "state": inner.state.as_str(),
                "reason": inner.reason,
                "cleanup": inner.cleanup,
            }),
        ));
    }
    Ok(())
}

/// Handle one `debug_session` call.
pub async fn handle_debug_session(
    server: &NeovimMcpServer,
    request: DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    server.debug_session.reap_idle().await;
    match request.action {
        DebugSessionAction::Start => start_session(server, &request).await,
        DebugSessionAction::Status => status_session(server, &request).await,
        DebugSessionAction::Stop => stop_session(server, &request).await,
        DebugSessionAction::Clear => clear_session(server, &request).await,
        DebugSessionAction::Wait => wait_session(server, &request).await,
        DebugSessionAction::Mark => mark_session(server, &request).await,
        DebugSessionAction::Read => read_session(server, &request).await,
        DebugSessionAction::Draft => draft_session(server, &request).await,
    }
}

async fn start_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let resolved = resolve_target(server, req.connection_id.as_deref(), req.target.as_deref())
        .map_err(LiveDenied::into_mcp)?;
    let scopes = normalize_scopes(req.capture.clone());
    if scopes.contains(&CaptureScope::Calls) && !calls_filters_configured(req.filters.as_ref()) {
        return Err(denied(
            "invalid_params",
            "calls capture requires filters.calls.files or filters.calls.roots naming at least one traced file or directory",
            json!({ "connection_id": resolved.connection_id, "scope": "calls" }),
        ));
    }
    if scopes.contains(&CaptureScope::Variables)
        && !super::breakpoint::variables_filters_configured(req.filters.as_ref())
    {
        return Err(denied(
            "invalid_params",
            "variables capture requires filters.variables.files or filters.variables.roots and at least one authorized variable name in filters.variables.names",
            json!({ "connection_id": resolved.connection_id, "scope": "variables" }),
        ));
    }
    let scope_names: Vec<String> = scopes
        .iter()
        .map(|scope| scope.as_str().to_string())
        .collect();
    let duration_ms = req
        .duration_ms
        .unwrap_or(DEFAULT_CAPTURE_MS)
        .clamp(1, MAX_CAPTURE_MS);
    let approval_timeout_ms = req
        .approval_timeout_ms
        .unwrap_or(DEFAULT_APPROVAL_TIMEOUT_MS)
        .clamp(1, MAX_APPROVAL_TIMEOUT_MS);
    if let Some(filters) = &req.filters
        && !filters.is_object()
        && !filters.is_null()
    {
        return Err(denied(
            "invalid_params",
            "filters must be a JSON object",
            json!({}),
        ));
    }

    let identity = crate::neovim::probe_identity(
        resolved.client.as_ref(),
        identity_scope_for(&resolved.target),
        Duration::from_secs(2),
    )
    .await
    .map_err(|error| {
        denied(
            "target_rpc_failed",
            format!("identity probe failed: {error}"),
            json!({}),
        )
    })?;

    let dedicated = Arc::new(DedicatedClient::connect(&resolved.target).await.map_err(
        |message| {
            denied(
                "dedicated_channel_failed",
                message,
                json!({ "connection_id": resolved.connection_id }),
            )
        },
    )?);
    let dedicated_identity = match probe_identity_dedicated(&dedicated).await {
        Ok(identity) => identity,
        Err(error) => {
            let _ = dedicated.disconnect().await;
            return Err(denied(
                "dedicated_channel_failed",
                error,
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
    };
    if !identity_matches_original(&identity, &dedicated_identity) {
        let _ = dedicated.disconnect().await;
        return Err(denied(
            "target_mismatch",
            "the dedicated RPC channel answered from a different process",
            json!({ "connection_id": resolved.connection_id }),
        ));
    }

    // New capture-capable plugin protocol. Older plugins that only expose
    // debug_ui are refused explicitly instead of falling back to UI access.
    let capabilities = match plugin_call(
        &dedicated,
        "capture_capabilities",
        Vec::new(),
        Duration::from_secs(2),
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            let _ = dedicated.disconnect().await;
            let code = error.code;
            let message = match code {
                "plugin_incompatible" => {
                    "the target nvim-mcp plugin does not support debug sessions; update lua/nvim-mcp on the target".to_string()
                }
                _ => error.message,
            };
            return Err(denied(
                code,
                message,
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
    };
    if capabilities.get("session").and_then(Value::as_bool) != Some(true) {
        let _ = dedicated.disconnect().await;
        return Err(denied(
            "plugin_incompatible",
            "the target nvim-mcp plugin does not declare capture session support",
            json!({ "connection_id": resolved.connection_id }),
        ));
    }
    let filter_guarantee = capabilities
        .get("protocol")
        .and_then(Value::as_u64)
        .is_some_and(|protocol| protocol >= 3)
        || capabilities.get("filtered_errors").and_then(Value::as_bool) == Some(true);
    if !filter_guarantee {
        let _ = dedicated.disconnect().await;
        return Err(denied(
            "plugin_incompatible",
            "the target nvim-mcp plugin is too old to guarantee filtered error and frame evidence; update lua/nvim-mcp on the target before starting a capture",
            json!({
                "connection_id": resolved.connection_id,
                "target_protocol": capabilities.get("protocol").cloned().unwrap_or(Value::Null),
            }),
        ));
    }
    for scope in &scopes {
        if !capability_enabled(&capabilities, *scope) {
            let _ = dedicated.disconnect().await;
            return Err(denied(
                "unsupported_capability",
                format!(
                    "the target plugin does not implement the requested capture scope `{}`",
                    scope.as_str()
                ),
                json!({
                    "connection_id": resolved.connection_id,
                    "scope": scope.as_str(),
                    "capabilities": capabilities,
                }),
            ));
        }
    }

    let session_id = server.debug_session.next_id("rec");
    let mcp_session_id = server.debug_session.id().to_string();
    let seed = format!(
        "{session_id}:{mcp_session_id}:{}:{}:{}",
        resolved.connection_id, resolved.generation, resolved.target
    );
    let handle_id = random_token("cap", &seed);
    let challenge = random_token("ch", &seed);
    let nonce = random_token("nonce", &seed);
    let now = Instant::now();
    let capture_deadline = now + Duration::from_millis(duration_ms);
    let authorization_deadline = capture_deadline + Duration::from_millis(READ_GRACE_MS);
    let expires_at = (chrono::Utc::now() + chrono::Duration::milliseconds(duration_ms as i64))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let expires_at_ms = (chrono::Utc::now() + chrono::Duration::milliseconds(duration_ms as i64))
        .timestamp_millis() as u64;

    // Atomically reserve target ownership before asking the local user.
    let reserve = plugin_call(
        &dedicated,
        "capture_reserve",
        vec![json!({
            "handle_id": handle_id,
            "session_id": session_id,
            "mcp_session_id": mcp_session_id,
            "connection_id": resolved.connection_id,
            "generation": resolved.generation,
            "target": resolved.target,
            "scopes": scope_names,
            "filters": req.filters,
            "expires_at_ms": expires_at_ms,
            "read_grace_ms": READ_GRACE_MS,
        })],
        Duration::from_secs(2),
    )
    .await;
    if let Err(error) = reserve {
        let _ = dedicated.disconnect().await;
        let code = match error.code {
            "plugin_missing" => "plugin_missing",
            "plugin_incompatible" => "plugin_incompatible",
            "busy" => "capture_busy",
            other => other,
        };
        let message = match code {
            "plugin_incompatible" => {
                "the target nvim-mcp plugin does not support capture reservations; update lua/nvim-mcp on the target".to_string()
            }
            _ => error.message,
        };
        return Err(denied(
            code,
            message,
            json!({
                "connection_id": resolved.connection_id,
                "scope": scope_names,
            }),
        ));
    }

    let cleanup_reservation = |reason: String| {
        let dedicated = Arc::clone(&dedicated);
        let handle_id = handle_id.clone();
        async move {
            let _ = plugin_call(
                &dedicated,
                "capture_release",
                vec![json!(handle_id), json!(reason)],
                Duration::from_millis(800),
            )
            .await;
            let _ = dedicated.disconnect().await;
        }
    };

    let (cols, rows) = match existing_ui_size(&resolved.client).await {
        Ok(size) => size,
        Err(error) => {
            cleanup_reservation("size probe failed".to_string()).await;
            return Err(error.into_mcp());
        }
    };

    let present_args = json!({
        "challenge": challenge,
        "nonce": nonce,
        "handle_id": handle_id,
        "session_id": session_id,
        "mcp_session_id": mcp_session_id,
        "connection_id": resolved.connection_id,
        "generation": resolved.generation,
        "target": resolved.target,
        "kind": "capture",
        "permissions": scope_names,
        "scopes": scope_names,
        "duration_ms": duration_ms,
        "read_grace_ms": READ_GRACE_MS,
        "ttl_ms": duration_ms,
        "expires_at_ms": expires_at_ms,
        "size": { "cols": cols, "rows": rows },
    });
    if let Err(error) = plugin_call(
        &dedicated,
        "present",
        vec![present_args],
        Duration::from_secs(2),
    )
    .await
    {
        cleanup_reservation("consent prompt could not be presented".to_string()).await;
        return Err(error.into_mcp());
    }

    let approval_deadline = Instant::now() + Duration::from_millis(approval_timeout_ms);
    let decision = loop {
        if Instant::now() >= approval_deadline {
            let _ = plugin_call(
                &dedicated,
                "deny",
                vec![json!(challenge), json!("approval timeout")],
                Duration::from_millis(500),
            )
            .await;
            cleanup_reservation("approval timeout".to_string()).await;
            return Err(denied(
                "authorization_timeout",
                format!(
                    "the local confirmation prompt was not answered within {approval_timeout_ms} ms"
                ),
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
        match server.get_connection_pinned(&resolved.connection_id) {
            Ok(pinned) if pinned.generation == resolved.generation => {}
            _ => {
                let _ = plugin_call(
                    &dedicated,
                    "deny",
                    vec![json!(challenge), json!("target connection changed")],
                    Duration::from_millis(500),
                )
                .await;
                cleanup_reservation("target connection changed".to_string()).await;
                return Err(denied(
                    "authorization_invalidated",
                    "the target connection changed while waiting for approval",
                    json!({ "connection_id": resolved.connection_id }),
                ));
            }
        }
        match plugin_call(
            &dedicated,
            "status",
            vec![json!(challenge)],
            Duration::from_millis(500),
        )
        .await
        {
            Ok(status) => {
                let found = status
                    .get("found")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !found {
                    cleanup_reservation("confirmation challenge was not recorded".to_string())
                        .await;
                    return Err(denied(
                        "invalid_confirmation",
                        "the local plugin did not record the challenge",
                        json!({ "connection_id": resolved.connection_id }),
                    ));
                }
                let decision_text = status
                    .get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("pending");
                match decision_text {
                    "pending" => {}
                    "deny" | "cancelled" | "revoked" => {
                        let reason = status
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("denied by local user");
                        let _ = plugin_call(
                            &dedicated,
                            "clear",
                            vec![json!(challenge)],
                            Duration::from_millis(500),
                        )
                        .await;
                        cleanup_reservation(format!("denied: {reason}")).await;
                        let code = if decision_text == "revoked" {
                            "authorization_revoked"
                        } else {
                            "authorization_denied"
                        };
                        return Err(denied(
                            code,
                            format!("the local user did not authorize live capture: {reason}"),
                            json!({
                                "connection_id": resolved.connection_id,
                                "requested_scopes": scope_names,
                            }),
                        ));
                    }
                    "allow" => {
                        let actual_permissions: Vec<String> = status
                            .get("permissions")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let actual_scopes: Vec<String> = status
                            .get("scopes")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let fields_ok = status.get("challenge").and_then(Value::as_str)
                            == Some(challenge.as_str())
                            && status.get("nonce").and_then(Value::as_str) == Some(nonce.as_str())
                            && status.get("handle_id").and_then(Value::as_str)
                                == Some(handle_id.as_str())
                            && status.get("session_id").and_then(Value::as_str)
                                == Some(session_id.as_str())
                            && status.get("mcp_session_id").and_then(Value::as_str)
                                == Some(mcp_session_id.as_str())
                            && status.get("connection_id").and_then(Value::as_str)
                                == Some(resolved.connection_id.as_str())
                            && status.get("generation").and_then(Value::as_u64)
                                == Some(resolved.generation)
                            && status.get("kind").and_then(Value::as_str) == Some("capture")
                            && status.get("pid").and_then(Value::as_u64) == identity.pid
                            && identity_matches_original(
                                &identity,
                                &json!({
                                    "pid": status.get("pid").cloned().unwrap_or(Value::Null),
                                    "servername": status.get("servername").cloned().unwrap_or(Value::Null),
                                }),
                            )
                            && actual_permissions == scope_names
                            && actual_scopes == scope_names;
                        if !fields_ok {
                            let _ = plugin_call(
                                &dedicated,
                                "revoke",
                                vec![json!(handle_id), json!("invalid confirmation fields")],
                                Duration::from_millis(500),
                            )
                            .await;
                            cleanup_reservation("invalid confirmation fields".to_string()).await;
                            return Err(denied(
                                "invalid_confirmation",
                                "the confirmation response did not match the challenge, target identity, session, capture kind or scopes",
                                json!({ "connection_id": resolved.connection_id }),
                            ));
                        }
                        break "allow";
                    }
                    other => {
                        cleanup_reservation("unknown confirmation decision".to_string()).await;
                        return Err(denied(
                            "invalid_confirmation",
                            format!("unknown confirmation decision: {other}"),
                            json!({ "connection_id": resolved.connection_id }),
                        ));
                    }
                }
            }
            Err(error) if matches!(error.code, "plugin_missing" | "plugin_incompatible") => {
                cleanup_reservation("plugin missing during confirmation".to_string()).await;
                return Err(error.into_mcp());
            }
            Err(error) if error.code == "target_rpc_failed" => {
                if !dedicated.is_alive() {
                    cleanup_reservation("dedicated channel disconnected".to_string()).await;
                    return Err(denied(
                        "target_disconnected",
                        "the dedicated channel disconnected during confirmation",
                        json!({ "connection_id": resolved.connection_id }),
                    ));
                }
            }
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    debug_assert_eq!(decision, "allow");

    // Recheck the pinned connection and identity after approval.
    let pinned = match server.get_connection_pinned(&resolved.connection_id) {
        Ok(pinned) if pinned.generation == resolved.generation => pinned,
        _ => {
            cleanup_reservation("target connection changed after approval".to_string()).await;
            return Err(denied(
                "authorization_invalidated",
                "the target connection was replaced while approving",
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
    };
    let _ = pinned;
    match probe_identity_dedicated(&dedicated).await {
        Ok(actual) if identity_matches_original(&identity, &actual) => {}
        Ok(_) => {
            cleanup_reservation("target identity changed after approval".to_string()).await;
            return Err(denied(
                "authorization_invalidated",
                "the target identity changed while approving",
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
        Err(error) => {
            cleanup_reservation("identity recheck failed".to_string()).await;
            return Err(denied(
                "target_rpc_failed",
                error,
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
    }

    // Activate installed collectors. Any partial installation is rolled back.
    let activation = match plugin_call(
        &dedicated,
        "capture_activate",
        vec![json!(handle_id)],
        Duration::from_secs(2),
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            let _ = plugin_call(
                &dedicated,
                "revoke",
                vec![json!(handle_id), json!(error.message)],
                Duration::from_millis(500),
            )
            .await;
            cleanup_reservation(format!("collector activation failed: {}", error.message)).await;
            let code = error.code;
            return Err(denied(
                code,
                format!(
                    "capture collectors could not be installed; the reservation was released: {}",
                    error.message
                ),
                json!({ "connection_id": resolved.connection_id, "requested_scopes": scope_names }),
            ));
        }
    };
    let mut receipt_problems: Vec<String> = Vec::new();
    if activation.get("active").and_then(Value::as_bool) != Some(true) {
        receipt_problems.push("activation did not confirm active ownership".to_string());
    }
    let owner = activation.get("owner");
    if owner
        .and_then(|owner| owner.get("handle_id"))
        .and_then(Value::as_str)
        != Some(handle_id.as_str())
    {
        receipt_problems.push("owner handle did not match the reservation".to_string());
    }
    if owner
        .and_then(|owner| owner.get("state"))
        .and_then(Value::as_str)
        != Some("active")
    {
        receipt_problems.push("target owner was not active after activation".to_string());
    }
    let collector = activation.get("collector");
    if collector
        .and_then(|collector| collector.get("started"))
        .and_then(Value::as_bool)
        != Some(true)
    {
        receipt_problems.push("collector receipt did not confirm installation".to_string());
    }
    if collector
        .and_then(|collector| collector.get("handle_id"))
        .and_then(Value::as_str)
        != Some(handle_id.as_str())
    {
        receipt_problems.push("collector receipt handle did not match".to_string());
    }
    let has_all_scopes = if let Some(returned) = collector
        .and_then(|collector| collector.get("scopes"))
        .and_then(Value::as_array)
    {
        let mut returned_names: Vec<String> = returned
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        returned_names.sort();
        returned_names.dedup();
        let mut requested = scope_names.clone();
        requested.sort();
        requested.dedup();
        returned_names == requested
    } else {
        false
    };
    if !has_all_scopes {
        receipt_problems.push("collector receipt scopes did not match the request".to_string());
    }
    if receipt_problems.is_empty() {
        match plugin_call(
            &dedicated,
            "capture_pull",
            vec![json!(handle_id), json!(0), json!(1), json!(false)],
            Duration::from_millis(800),
        )
        .await
        {
            Ok(value) if value.get("state").and_then(Value::as_str) == Some("absent") => {
                receipt_problems
                    .push("target capture queue was absent after activation".to_string());
            }
            Ok(_) => {}
            Err(error) => {
                receipt_problems.push(format!(
                    "target capture queue could not be verified: {}",
                    error.message
                ));
            }
        }
    }
    if !receipt_problems.is_empty() {
        let detail = receipt_problems.join("; ");
        let _ = plugin_call(
            &dedicated,
            "revoke",
            vec![json!(handle_id), json!(detail)],
            Duration::from_millis(500),
        )
        .await;
        cleanup_reservation(format!("collector receipt rejected: {detail}")).await;
        return Err(denied(
            "collector_invalid_receipt",
            format!(
                "capture activation did not confirm the requested collectors; the reservation was released: {detail}"
            ),
            json!({
                "connection_id": resolved.connection_id,
                "requested_scopes": scope_names,
                "problems": receipt_problems,
            }),
        ));
    }

    // When UI observation is granted, attach a dedicated UI channel that
    // preserves the target's existing editor size and frame history. Failure
    // rolls back the already activated collectors and reservation.
    let mut ui_runtime: Option<Arc<UiRuntime>> = None;
    let mut ui_attached = false;
    if scopes.contains(&CaptureScope::Ui) {
        if usize::from(cols) > crate::neovim::ui::grid::MAX_GRID_COLS
            || usize::from(rows) > crate::neovim::ui::grid::MAX_GRID_ROWS
        {
            cleanup_reservation("capture UI dimensions exceed supported grid".to_string()).await;
            return Err(denied(
                "unsupported_dimensions",
                format!("existing UI size {cols}x{rows} exceeds the supported 500x200 grid"),
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
        let runtime = UiRuntime::new(
            mcp_session_id.clone(),
            format!("capture-{handle_id}"),
            cols.max(1),
            rows.max(1),
        );
        let Some(receiver) = dedicated.subscribe_redraw() else {
            runtime.cancel_waits();
            runtime.close();
            cleanup_reservation("capture UI cannot subscribe to redraw notifications".to_string())
                .await;
            return Err(denied(
                "ui_attach_failed",
                "the dedicated channel cannot deliver redraw notifications",
                json!({ "connection_id": resolved.connection_id }),
            ));
        };
        runtime.set_persistent(true);
        runtime.spawn_redraw_consumer(receiver);
        let (_generation, before_seq) =
            runtime.prepare_attach(cols, rows, false, "capture ui attach");
        let attach_error =
            match timeout(Duration::from_secs(3), dedicated.ui_attach(cols, rows)).await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error),
                Err(_) => Some("nvim_ui_attach timed out".to_string()),
            };
        if let Some(error) = attach_error {
            runtime.cancel_waits();
            runtime.close();
            cleanup_reservation("capture UI attach failed".to_string()).await;
            return Err(denied(
                "ui_attach_failed",
                format!(
                    "dedicated UI attach failed while the normal connection stayed usable: {error}"
                ),
                json!({ "connection_id": resolved.connection_id }),
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        match runtime
            .wait_for_frame(before_seq, Some(cols), Some(rows), deadline)
            .await
        {
            Ok(_) => {
                ui_runtime = Some(runtime);
                ui_attached = true;
            }
            Err(error) => {
                let _ = timeout(Duration::from_secs(1), dedicated.ui_detach()).await;
                runtime.cancel_waits();
                runtime.close();
                cleanup_reservation("capture UI first frame missing".to_string()).await;
                return Err(denied(
                    "ui_attach_failed",
                    format!(
                        "dedicated UI did not publish an initial {cols}x{rows} frame ({})",
                        error.code()
                    ),
                    json!({ "connection_id": resolved.connection_id }),
                ));
            }
        }
    }

    let source_registry = SourceRegistry::new(identity.cwd.as_deref(), req.filters.as_ref());
    let recording = Arc::new(RecordingSession {
        id: session_id.clone(),
        handle_id: handle_id.clone(),
        mcp_session_id: mcp_session_id.clone(),
        connection: ConnectionRef {
            connection_id: resolved.connection_id.clone(),
            generation: resolved.generation,
        },
        target: resolved.target.clone(),
        identity,
        created_at: now_rfc3339(),
        expires_at,
        duration_ms,
        filters: req.filters.clone(),
        capture_deadline,
        authorization_deadline,
        capabilities: capabilities.clone(),
        scopes,
        dedicated,
        ui: StdMutex::new(ui_runtime),
        ui_attached: AtomicBool::new(ui_attached),
        sources: StdMutex::new(source_registry),
        breakpoints: StdMutex::new(BreakpointStore::default()),
        stack_store: StdMutex::new(None),
        drafts: StdMutex::new(BTreeMap::new()),
        changes: tokio::sync::watch::channel(0).0,
        inner: AsyncMutex::new(RecordingInner {
            state: CaptureState::Recording,
            read_deadline: None,
            cleanup: None,
            reason: None,
            cleared: false,
            release_attempted: false,
            timeline: Timeline::new(),
            next_source_seq: 0,
            target_dropped: json!({ "total": 0, "by_type": {} }),
            target_losses: Vec::new(),
            last_target_dropped_total: 0,
            ui_frames: BTreeMap::new(),
            ui_frame_counter: 0,
            gaps: Vec::new(),
            coverage: None,
            queue: None,
        }),
        invalidated: AtomicBool::new(false),
        invalidate_reason: StdMutex::new(None),
        invalidate_code: StdMutex::new(None),
    });
    server
        .debug_session
        .insert_recording(Arc::clone(&recording));
    // Background ownership monitor pulls target batches even while no Agent
    // call is in flight and finalizes deadlines/local revocations.
    {
        let weak = Arc::downgrade(&recording);
        let server_for_monitor = server.clone();
        tokio::spawn(async move {
            monitor_loop(server_for_monitor, weak).await;
        });
    }

    let mut warnings = Vec::new();
    if recording.scopes.contains(&CaptureScope::Ui) {
        warnings.push(
            "UI observation can expose visible text on the target; only the granted scopes are collected".to_string(),
        );
    }
    warnings.push(
        "capture stops at its deadline; after a normal stop the frozen copy stays readable for at most 60000 ms unless revoked".to_string(),
    );
    let inner = recording.inner.lock().await;
    let data = recording.describe_state(&inner, Instant::now());
    tool_result(envelope(
        json!({
            "session_id": session_id,
            "mcp_session_id": mcp_session_id,
            "handle_id": handle_id,
            "connection_id": resolved.connection_id,
        }),
        data,
        warnings,
        None,
    ))
}

fn require_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<Arc<RecordingSession>, McpError> {
    let session_id = req.session_id.clone().ok_or_else(|| {
        denied(
            "invalid_params",
            "session_id is required for this action",
            json!({}),
        )
    })?;
    server.debug_session.recording(&session_id).ok_or_else(|| {
        denied(
            "unknown_session",
            format!("unknown or released capture session: {session_id}"),
            json!({ "session_id": session_id }),
        )
    })
}

fn merge_gaps(existing: &mut Vec<Value>, incoming: &Value) {
    let Some(items) = incoming.as_array() else {
        return;
    };
    for item in items {
        let duplicate = existing.iter().any(|known| {
            known.get("source_seq") == item.get("source_seq")
                && known.get("channel") == item.get("channel")
                && known.get("reason") == item.get("reason")
        });
        if !duplicate && existing.len() < 128 {
            existing.push(item.clone());
        }
    }
}

/// Pull one incremental batch from the target queue into the Rust copy and
/// assign the Rust receive sequence used by paged reads.
async fn pull_target(
    session: &RecordingSession,
    inner: &mut RecordingInner,
) -> Result<(), McpError> {
    let result = plugin_call(
        &session.dedicated,
        "capture_pull",
        vec![
            json!(session.handle_id),
            json!(inner.next_source_seq),
            json!(512),
            json!(false),
        ],
        Duration::from_millis(800),
    )
    .await;
    let applied_upto = apply_pull_result(session, inner, result).await?;
    if applied_upto > 0 {
        // Two-phase acknowledgement: entries stay in the target queue until
        // the response has been decoded and stored here. A pull timeout that
        // races a busy target can no longer consume undelivered records.
        let _ = plugin_call(
            &session.dedicated,
            "capture_consume",
            vec![json!(session.handle_id), json!(applied_upto)],
            Duration::from_millis(800),
        )
        .await;
    }
    Ok(())
}

async fn pull_target_shared(
    session: &RecordingSession,
    inner: &mut RecordingInner,
    client: &SharedNeovimClient,
) -> Result<(), McpError> {
    let result = plugin_call_shared(
        client,
        "capture_pull",
        vec![
            json!(session.handle_id),
            json!(inner.next_source_seq),
            json!(512),
            json!(false),
        ],
        Duration::from_millis(800),
    )
    .await;
    let applied_upto = apply_pull_result(session, inner, result).await?;
    if applied_upto > 0 {
        let _ = plugin_call_shared(
            client,
            "capture_consume",
            vec![json!(session.handle_id), json!(applied_upto)],
            Duration::from_millis(800),
        )
        .await;
    }
    Ok(())
}

fn sanitize_error_entry(entry: &mut Value) {
    let Some(object) = entry.as_object() else {
        *entry = json!({
            "type": "error",
            "source": "messages",
            "message": "error details withheld (message text redacted)",
            "message_redacted": true,
        });
        return;
    };
    let error_code = object
        .get("error_code")
        .and_then(Value::as_str)
        .filter(|code| {
            code.len() <= 16
                && code.starts_with('E')
                && code[1..].chars().all(|digit| digit.is_ascii_digit())
        })
        .map(str::to_string);
    let error_class = object
        .get("error_class")
        .and_then(Value::as_str)
        .filter(|class| {
            class.len() <= 64
                && class
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
        })
        .map(str::to_string);
    let file = object
        .get("file")
        .and_then(Value::as_str)
        .filter(|path| !path.contains('\n') && !path.contains('\r'))
        .map(|path| path.chars().take(256).collect::<String>());
    let line = object.get("line").and_then(Value::as_u64);
    let source_seq = object.get("source_seq").cloned();
    let source_clock_ms = object.get("source_clock_ms").cloned();
    let stack_locations: Vec<Value> = object
        .get("stack_locations")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let file = item
                        .get("file")
                        .and_then(Value::as_str)?
                        .chars()
                        .take(256)
                        .collect::<String>();
                    let line = item.get("line").and_then(Value::as_u64)?;
                    Some(json!({ "file": file, "line": line }))
                })
                .take(8)
                .collect()
        })
        .unwrap_or_default();
    let message = match &error_code {
        Some(code) => format!("{code}: error details withheld (message text redacted)"),
        None => "error details withheld (message text redacted)".to_string(),
    };
    let mut clean = json!({
        "type": "error",
        "source": "messages",
        "message": message,
        "message_redacted": true,
    });
    if let Some(map) = clean.as_object_mut() {
        if let Some(code) = error_code {
            map.insert("error_code".to_string(), json!(code));
        }
        if let Some(class) = error_class {
            map.insert("error_class".to_string(), json!(class));
        }
        if let Some(file) = file {
            map.insert("file".to_string(), json!(file));
        }
        if let Some(line) = line {
            map.insert("line".to_string(), json!(line));
        }
        if let Some(source_seq) = source_seq {
            map.insert("source_seq".to_string(), source_seq);
        }
        if let Some(source_clock_ms) = source_clock_ms {
            map.insert("source_clock_ms".to_string(), source_clock_ms);
        }
        if !stack_locations.is_empty() {
            map.insert("stack_locations".to_string(), Value::Array(stack_locations));
        }
        if object
            .get("stack_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            map.insert("stack_truncated".to_string(), json!(true));
        }
    }
    *entry = clean;
}

async fn apply_pull_result(
    session: &RecordingSession,
    inner: &mut RecordingInner,
    result: Result<Value, LiveDenied>,
) -> Result<u64, McpError> {
    let value = match result {
        Ok(value) => value,
        Err(error) if error.code == "target_rpc_failed" => return Ok(0),
        Err(error) => {
            return Err(denied(
                error.code,
                error.message,
                json!({ "session_id": session.id }),
            ));
        }
    };
    let entries_anchor = inner.timeline.next_seq();
    let frame_id = session.capture_ui_frame(inner, entries_anchor);
    let mut added = 0usize;
    let mut applied_upto = 0u64;
    let mut changed_breakpoints: Vec<String> = Vec::new();
    if let Some(entries) = value.get("entries").and_then(Value::as_array) {
        for entry in entries {
            let mut entry = entry.clone();
            session.enrich_source_entry(&mut entry);
            if let Some(source_seq) = entry.get("source_seq").and_then(Value::as_u64) {
                applied_upto = applied_upto.max(source_seq);
                if source_seq > inner.next_source_seq {
                    inner.next_source_seq = source_seq;
                }
            }
            let entry_type = entry
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if entry_type.starts_with("call_")
                && entry
                    .get("source_identity")
                    .and_then(|identity| identity.get("included"))
                    .and_then(Value::as_bool)
                    != Some(true)
            {
                continue;
            }
            if entry_type == "error" {
                sanitize_error_entry(&mut entry);
            }
            if entry_type == "hit" {
                let breakpoint_id = entry
                    .get("breakpoint_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(breakpoint_id) = breakpoint_id
                    && session.breakpoint_source_changed(&breakpoint_id)
                {
                    if let Some(hit_id) = entry.get("hit_id").and_then(Value::as_str) {
                        session.mark_hit_source_changed(hit_id);
                    }
                    if let Some(map) = entry.as_object_mut() {
                        map.insert("source_changed".to_string(), json!(true));
                        map.insert("valid".to_string(), json!(false));
                        let mut reasons = map
                            .get("reasons")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        reasons.push(json!("source_changed"));
                        map.insert("reasons".to_string(), Value::Array(reasons));
                    }
                    changed_breakpoints.push(breakpoint_id);
                }
            }
            if let Some(frame_id) = &frame_id
                && let Some(map) = entry.as_object_mut()
                && !map.contains_key("ui_frame_id")
            {
                map.insert("ui_frame_id".to_string(), json!(frame_id));
            }
            inner.timeline.push(entry);
            added += 1;
        }
    }
    for breakpoint_id in changed_breakpoints {
        let _ = plugin_call(
            &session.dedicated,
            "capture_breakpoint_remove",
            vec![json!(session.handle_id), json!(breakpoint_id)],
            Duration::from_millis(500),
        )
        .await;
    }
    if let Some(next_seq) = value.get("next_seq").and_then(Value::as_u64)
        && next_seq > inner.next_source_seq
    {
        inner.next_source_seq = next_seq;
    }
    if let Some(dropped) = value.get("dropped") {
        let new_total = dropped.get("total").and_then(Value::as_u64).unwrap_or(0);
        if new_total > inner.last_target_dropped_total {
            let delta = new_total - inner.last_target_dropped_total;
            let loss = json!({
                "kind": "target_queue_overflow",
                "channel": "capture_queue",
                "reason": "target_queue_overflow",
                "dropped": delta,
                "dropped_total": new_total,
                "source_from_seq": dropped.get("from_seq").cloned().unwrap_or(Value::Null),
                "source_to_seq": dropped.get("to_seq").cloned().unwrap_or(Value::Null),
                "after_receive_seq": entries_anchor,
            });
            if inner.target_losses.len() >= 32 {
                inner.target_losses.remove(0);
            }
            inner.target_losses.push(loss.clone());
            let loss_gap_count = inner
                .gaps
                .iter()
                .filter(|gap| {
                    gap.get("reason").and_then(Value::as_str) == Some("target_queue_overflow")
                })
                .count();
            if loss_gap_count < 8 {
                inner.gaps.push(loss);
            }
        }
        inner.last_target_dropped_total = new_total;
        inner.target_dropped = dropped.clone();
    }
    if let Some(gaps) = value.get("gaps") {
        merge_gaps(&mut inner.gaps, gaps);
    }
    if let Some(coverage) = value.get("coverage") {
        inner.coverage = Some(coverage.clone());
    }
    if let Some(queue) = value.get("queue") {
        inner.queue = Some(queue.clone());
    }
    if value.get("state").and_then(Value::as_str) == Some("absent")
        && inner.state == CaptureState::Recording
        && !inner.release_attempted
    {
        let gap = json!({
            "channel": "capture_pull",
            "reason": "queue_missing",
            "detail": "target capture queue disappeared while the session was recording",
        });
        if inner.gaps.len() < 128 {
            inner.gaps.push(gap.clone());
        }
        inner.timeline.push(json!({
            "type": "coverage_gap",
            "channel": "capture_pull",
            "reason": "queue_missing",
            "detail": "target capture queue disappeared while the session was recording",
        }));
        added += 1;
    }
    if added > 0 {
        session.notify();
    }
    Ok(if added > 0 { applied_upto } else { 0 })
}

/// Drain active capture queues after a normal `exec_lua` tool call returns.
///
/// The independent client is waiting for the action response while the
/// target is idle, so pulling over the same shared connection avoids starving
/// the background dedicated monitor during rapid scripted interactions and
/// keeps the short target queue from overflowing.
pub async fn drain_for_exec_lua(
    server: &NeovimMcpServer,
    connection_id: &str,
    client: &SharedNeovimClient,
) {
    drain_for_exec_lua_session(&server.debug_session, connection_id, client).await;
}

/// Drain recordings for one successful Lua call using a session handle that
/// can live in the execution task without retaining the whole server.
pub async fn drain_for_exec_lua_session(
    debug_session: &super::session::DebugSession,
    connection_id: &str,
    client: &SharedNeovimClient,
) {
    let recordings = debug_session.recordings_for_connection(connection_id);
    for recording in recordings {
        let Ok(mut inner) = timeout(Duration::from_millis(120), recording.inner.lock()).await
        else {
            continue;
        };
        if inner.state != CaptureState::Recording || inner.release_attempted {
            continue;
        }
        let _ = pull_target_shared(&recording, &mut inner, client).await;
    }
}

/// Frozen copies keep a local revocation entry on the target. After the
/// collector channel is closed, check that lightweight tombstone over the
/// normal pinned connection before serving any read.
async fn check_frozen_revocation(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
    inner: &mut RecordingInner,
) -> Result<(), McpError> {
    if session.is_invalidated() {
        return Err(denied(
            "authorization_invalidated",
            "capture authorization is no longer valid",
            json!({ "session_id": session.id, "handle_id": session.handle_id }),
        ));
    }
    let pinned = match server.get_connection_pinned(&session.connection.connection_id) {
        Ok(pinned) if pinned.generation == session.connection.generation => pinned,
        _ => {
            session.mark_invalidated(
                "target connection unavailable for frozen read",
                "authorization_invalidated",
            );
            close_monitor_session(
                inner,
                "target connection unavailable for frozen read".into(),
            );
            return Err(denied(
                "authorization_invalidated",
                "the authorized target connection is no longer available",
                json!({ "session_id": session.id, "handle_id": session.handle_id }),
            ));
        }
    };
    match plugin_call_shared(
        &pinned.client,
        "capture_status",
        vec![json!(session.handle_id)],
        Duration::from_millis(800),
    )
    .await
    {
        Ok(status) => {
            let revoked = status
                .get("revoked")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || status.get("state").and_then(Value::as_str) == Some("revoked");
            if revoked {
                let reason = status
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("revoked locally")
                    .to_string();
                session.mark_invalidated(
                    format!("local user revoked: {reason}"),
                    "authorization_revoked",
                );
                close_monitor_session(inner, reason.clone());
                return Err(denied(
                    "authorization_revoked",
                    "capture authorization was revoked by the local user",
                    json!({ "session_id": session.id, "handle_id": session.handle_id }),
                ));
            }
            Ok(())
        }
        Err(error) if matches!(error.code, "plugin_missing" | "plugin_incompatible") => {
            session.mark_invalidated(
                "plugin missing during frozen read",
                "authorization_invalidated",
            );
            close_monitor_session(inner, "plugin missing during frozen read".into());
            Err(denied(
                "plugin_incompatible",
                "the nvim-mcp capture plugin is no longer available on the target",
                json!({ "session_id": session.id }),
            ))
        }
        Err(error) if error.code == "target_rpc_failed" => {
            // A busy but alive target can miss one lightweight poll; a lost
            // connection is already rejected by get_connection_pinned above.
            if !pinned.client.is_alive() {
                session.mark_invalidated(
                    "target disconnected during frozen read",
                    "authorization_invalidated",
                );
                close_monitor_session(inner, "target disconnected during frozen read".into());
                return Err(denied(
                    "authorization_invalidated",
                    "the authorized target disconnected",
                    json!({ "session_id": session.id }),
                ));
            }
            Ok(())
        }
        Err(_) => Ok(()),
    }
}

/// Refresh a session against local revocations, connection replacement,
/// capture/read deadlines and target-side local stop/revoke state.
async fn refresh_session(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
    inner: &mut RecordingInner,
) -> Result<(), McpError> {
    let now = Instant::now();
    if session.is_invalidated() {
        let (reason, code) = session.invalidate_reason().unwrap_or_else(|| {
            (
                "authorization invalidated".to_string(),
                "authorization_invalidated",
            )
        });
        inner.state = CaptureState::Closed;
        inner.read_deadline = None;
        inner.reason = Some(reason.clone());
        inner.cleared = true;
        inner.clear_data();
        session.clear_retained_caches();
        if !inner.release_attempted {
            inner.release_attempted = true;
            inner.cleanup = Some(release_target(session, &reason).await);
        }
        return Err(denied(
            code,
            "capture authorization is no longer valid",
            json!({ "session_id": session.id, "handle_id": session.handle_id }),
        ));
    }
    match inner.state {
        CaptureState::Recording => {
            // Generation and channel checks happen before any target read.
            let generation_ok = server
                .connection_generation(&session.connection.connection_id)
                .is_some_and(|generation| generation == session.connection.generation);
            if !generation_ok || !session.dedicated.is_alive() {
                session.mark_invalidated(
                    "target connection or generation changed",
                    "authorization_invalidated",
                );
                inner.state = CaptureState::Closed;
                inner.read_deadline = None;
                inner.reason = Some("target connection or generation changed".to_string());
                inner.cleared = true;
                inner.clear_data();
                inner.release_attempted = true;
                let cleanup = if session.dedicated.is_alive() {
                    release_target(session, "target connection changed").await
                } else {
                    let mut cleanup =
                        CaptureCleanup::pending("target disconnected before cleanup receipt");
                    cleanup.dedicated_closed = true;
                    cleanup
                };
                inner.cleanup = Some(cleanup);
                return Err(denied(
                    "authorization_invalidated",
                    "the authorized target connection is no longer available",
                    json!({ "session_id": session.id, "handle_id": session.handle_id }),
                ));
            }
            let _ = pull_target(session, inner).await;
            if now >= session.capture_deadline {
                inner.state = CaptureState::Frozen;
                let remaining = session
                    .authorization_deadline()
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(READ_GRACE_MS));
                inner.read_deadline = Some(now + remaining);
                inner.reason = Some("capture deadline reached".to_string());
                if !inner.release_attempted {
                    inner.release_attempted = true;
                    inner.cleanup = Some(release_target(session, "capture deadline reached").await);
                }
                return Ok(());
            }
            // Target-side local commands (stop, revoke, local deadline) are
            // authoritative and surface on the next ownership check.
            match plugin_call(
                &session.dedicated,
                "capture_status",
                vec![json!(session.handle_id)],
                Duration::from_millis(800),
            )
            .await
            {
                Ok(status) => {
                    let state = status
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("absent");
                    let revoked = status
                        .get("revoked")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let reason = status
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if revoked || state == "revoked" {
                        let reason = reason.unwrap_or_else(|| "revoked locally".to_string());
                        session.mark_invalidated(
                            format!("local user revoked: {reason}"),
                            "authorization_revoked",
                        );
                        inner.state = CaptureState::Closed;
                        inner.read_deadline = None;
                        inner.reason = Some(reason);
                        inner.cleared = true;
                        inner.clear_data();
                        if !inner.release_attempted {
                            inner.release_attempted = true;
                            inner.cleanup = Some(release_target(session, "revoked locally").await);
                        }
                        return Err(denied(
                            "authorization_revoked",
                            "capture authorization was revoked by the local user",
                            json!({ "session_id": session.id, "handle_id": session.handle_id }),
                        ));
                    }
                    if state == "stopped" || state == "expired" {
                        inner.state = CaptureState::Frozen;
                        let remaining = session
                            .authorization_deadline()
                            .saturating_duration_since(now)
                            .min(Duration::from_millis(READ_GRACE_MS));
                        inner.read_deadline = Some(now + remaining);
                        inner.reason = Some(if state == "stopped" {
                            "stopped by local user".to_string()
                        } else {
                            "capture deadline reached".to_string()
                        });
                        if !inner.release_attempted {
                            inner.release_attempted = true;
                            inner.cleanup =
                                Some(release_target(session, "capture stopped locally").await);
                        }
                        return Ok(());
                    }
                    if state == "absent" || state == "released" {
                        session.mark_invalidated(
                            "target capture owner disappeared",
                            "authorization_invalidated",
                        );
                        inner.state = CaptureState::Closed;
                        inner.read_deadline = None;
                        inner.reason = Some("target capture owner disappeared".to_string());
                        inner.cleared = true;
                        inner.clear_data();
                        if !inner.release_attempted {
                            inner.release_attempted = true;
                            inner.cleanup =
                                Some(release_target(session, "owner disappeared").await);
                        }
                        return Err(denied(
                            "authorization_invalidated",
                            "the target no longer reports the capture owner",
                            json!({ "session_id": session.id, "handle_id": session.handle_id }),
                        ));
                    }
                    Ok(())
                }
                Err(error) if matches!(error.code, "plugin_missing" | "plugin_incompatible") => {
                    session.mark_invalidated(
                        "plugin missing during capture",
                        "authorization_invalidated",
                    );
                    inner.state = CaptureState::Closed;
                    inner.read_deadline = None;
                    inner.reason = Some("plugin missing during capture".to_string());
                    inner.cleared = true;
                    inner.clear_data();
                    if !inner.release_attempted {
                        inner.release_attempted = true;
                        inner.cleanup = Some(release_target(session, "plugin missing").await);
                    }
                    Err(denied(
                        "plugin_incompatible",
                        "the nvim-mcp capture plugin is no longer available on the target",
                        json!({ "session_id": session.id }),
                    ))
                }
                Err(error) if error.code == "target_rpc_failed" => {
                    if !session.dedicated.is_alive() {
                        session.mark_invalidated(
                            "target disconnected during capture",
                            "authorization_invalidated",
                        );
                        inner.state = CaptureState::Closed;
                        inner.read_deadline = None;
                        inner.reason = Some("target disconnected during capture".to_string());
                        inner.cleared = true;
                        inner.clear_data();
                        inner.release_attempted = true;
                        let mut cleanup =
                            CaptureCleanup::pending("target disconnected before cleanup receipt");
                        cleanup.dedicated_closed = true;
                        inner.cleanup = Some(cleanup);
                        Err(denied(
                            "authorization_invalidated",
                            "the target dedicated channel disconnected",
                            json!({ "session_id": session.id }),
                        ))
                    } else {
                        // A busy target that missed one lightweight poll is not
                        // by itself a revocation.
                        Ok(())
                    }
                }
                Err(_) => Ok(()),
            }
        }
        CaptureState::Frozen => {
            check_frozen_revocation(server, session, inner).await?;
            if inner.expire_read_window(now) {
                session.clear_retained_caches();
            }
            Ok(())
        }
        CaptureState::Closed => Ok(()),
    }
}

async fn monitor_loop(server: NeovimMcpServer, weak: Weak<RecordingSession>) {
    let mut tick = 1u64;
    loop {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let Some(session) = weak.upgrade() else {
            break;
        };
        let mut inner = session.inner.lock().await;
        let terminal = monitor_tick(&server, &session, &mut inner, tick).await;
        drop(inner);
        if terminal {
            session.clear_retained_caches();
            break;
        }
        tick = tick.wrapping_add(1);
    }
}

fn close_monitor_session(inner: &mut RecordingInner, reason: String) {
    inner.state = CaptureState::Closed;
    inner.read_deadline = None;
    inner.reason = Some(reason);
    inner.cleared = true;
    inner.clear_data();
}

async fn monitor_tick(
    server: &NeovimMcpServer,
    session: &Arc<RecordingSession>,
    inner: &mut RecordingInner,
    tick: u64,
) -> bool {
    let now = Instant::now();
    if session.is_invalidated() {
        if inner.state == CaptureState::Closed && inner.cleanup.is_some() {
            return true;
        }
        let (reason, _) = session.invalidate_reason().unwrap_or_else(|| {
            (
                "authorization invalidated".to_string(),
                "authorization_invalidated",
            )
        });
        close_monitor_session(inner, reason.clone());
        if !inner.release_attempted {
            inner.release_attempted = true;
            inner.cleanup = Some(release_target(session, &reason).await);
        }
        return true;
    }
    match inner.state {
        CaptureState::Recording => {
            let generation_ok = server
                .connection_generation(&session.connection.connection_id)
                .is_some_and(|generation| generation == session.connection.generation);
            if !generation_ok || !session.dedicated.is_alive() {
                session.mark_invalidated(
                    "target connection or generation changed",
                    "authorization_invalidated",
                );
                close_monitor_session(inner, "target connection or generation changed".to_string());
                inner.release_attempted = true;
                let cleanup = if session.dedicated.is_alive() {
                    release_target(session, "target connection changed").await
                } else {
                    let mut cleanup =
                        CaptureCleanup::pending("target disconnected before cleanup receipt");
                    cleanup.dedicated_closed = true;
                    cleanup
                };
                inner.cleanup = Some(cleanup);
                return true;
            }
            // Check local stop/revoke/expiry about once a second. Revocation is
            // checked before pulling so no new data is collected after it.
            if tick.is_multiple_of(40) {
                match plugin_call(
                    &session.dedicated,
                    "capture_status",
                    vec![json!(session.handle_id)],
                    Duration::from_millis(800),
                )
                .await
                {
                    Ok(status) => {
                        let state = status
                            .get("state")
                            .and_then(Value::as_str)
                            .unwrap_or("absent");
                        let revoked = status
                            .get("revoked")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let reason = status
                            .get("reason")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if revoked || state == "revoked" {
                            let reason = reason.unwrap_or_else(|| "revoked locally".to_string());
                            session.mark_invalidated(
                                format!("local user revoked: {reason}"),
                                "authorization_revoked",
                            );
                            close_monitor_session(inner, reason);
                            if !inner.release_attempted {
                                inner.release_attempted = true;
                                inner.cleanup =
                                    Some(release_target(session, "revoked locally").await);
                            }
                            return true;
                        }
                        if state == "stopped" || state == "expired" {
                            let _ = pull_target(session, inner).await;
                            inner.state = CaptureState::Frozen;
                            let remaining = session
                                .authorization_deadline()
                                .saturating_duration_since(now)
                                .min(Duration::from_millis(READ_GRACE_MS));
                            inner.read_deadline = Some(now + remaining);
                            inner.reason = Some(if state == "stopped" {
                                "stopped by local user".to_string()
                            } else {
                                "capture deadline reached".to_string()
                            });
                            if !inner.release_attempted {
                                inner.release_attempted = true;
                                inner.cleanup =
                                    Some(release_target(session, "capture stopped locally").await);
                            }
                            return false;
                        }
                        if state == "absent" || state == "released" {
                            session.mark_invalidated(
                                "target capture owner disappeared",
                                "authorization_invalidated",
                            );
                            close_monitor_session(
                                inner,
                                "target capture owner disappeared".to_string(),
                            );
                            if !inner.release_attempted {
                                inner.release_attempted = true;
                                inner.cleanup =
                                    Some(release_target(session, "owner disappeared").await);
                            }
                            return true;
                        }
                    }
                    Err(error)
                        if matches!(error.code, "plugin_missing" | "plugin_incompatible") =>
                    {
                        session.mark_invalidated(
                            "plugin missing during capture",
                            "authorization_invalidated",
                        );
                        close_monitor_session(inner, "plugin missing during capture".to_string());
                        if !inner.release_attempted {
                            inner.release_attempted = true;
                            inner.cleanup = Some(release_target(session, "plugin missing").await);
                        }
                        return true;
                    }
                    Err(error) if error.code == "target_rpc_failed" => {
                        if !session.dedicated.is_alive() {
                            session.mark_invalidated(
                                "target disconnected during capture",
                                "authorization_invalidated",
                            );
                            close_monitor_session(
                                inner,
                                "target disconnected during capture".to_string(),
                            );
                            inner.release_attempted = true;
                            let mut cleanup = CaptureCleanup::pending(
                                "target disconnected before cleanup receipt",
                            );
                            cleanup.dedicated_closed = true;
                            inner.cleanup = Some(cleanup);
                            return true;
                        }
                    }
                    Err(_) => {}
                }
            }
            // Heartbeat every 2 seconds renews the target's 10-second lease.
            if tick.is_multiple_of(80) && inner.state == CaptureState::Recording {
                match plugin_call(
                    &session.dedicated,
                    "capture_heartbeat",
                    vec![json!(session.handle_id)],
                    Duration::from_millis(800),
                )
                .await
                {
                    Ok(value) => {
                        if value.get("alive").and_then(Value::as_bool) == Some(false) {
                            let state = value
                                .get("state")
                                .and_then(Value::as_str)
                                .unwrap_or("absent");
                            if state == "stopped" || state == "expired" {
                                let _ = pull_target(session, inner).await;
                                inner.state = CaptureState::Frozen;
                                let remaining = session
                                    .authorization_deadline()
                                    .saturating_duration_since(now)
                                    .min(Duration::from_millis(READ_GRACE_MS));
                                inner.read_deadline = Some(now + remaining);
                                inner.reason = Some(if state == "stopped" {
                                    "stopped by local user".to_string()
                                } else {
                                    "capture deadline reached".to_string()
                                });
                                if !inner.release_attempted {
                                    inner.release_attempted = true;
                                    inner.cleanup = Some(
                                        release_target(session, "capture heartbeat ended").await,
                                    );
                                }
                                return false;
                            }
                            session.mark_invalidated(
                                format!("capture heartbeat lost ownership: {state}"),
                                "authorization_invalidated",
                            );
                            close_monitor_session(
                                inner,
                                format!("capture heartbeat lost ownership: {state}"),
                            );
                            if !inner.release_attempted {
                                inner.release_attempted = true;
                                inner.cleanup = Some(
                                    release_target(session, "capture heartbeat lost ownership")
                                        .await,
                                );
                            }
                            return true;
                        }
                    }
                    Err(error) if error.code == "target_rpc_failed" => {
                        if !session.dedicated.is_alive() {
                            session.mark_invalidated(
                                "target disconnected during heartbeat",
                                "authorization_invalidated",
                            );
                            close_monitor_session(
                                inner,
                                "target disconnected during heartbeat".to_string(),
                            );
                            inner.release_attempted = true;
                            let mut cleanup = CaptureCleanup::pending(
                                "target disconnected before cleanup receipt",
                            );
                            cleanup.dedicated_closed = true;
                            inner.cleanup = Some(cleanup);
                            return true;
                        }
                    }
                    Err(_) => {}
                }
            }
            let _ = pull_target(session, inner).await;
            if now >= session.capture_deadline {
                inner.state = CaptureState::Frozen;
                let remaining = session
                    .authorization_deadline()
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(READ_GRACE_MS));
                inner.read_deadline = Some(now + remaining);
                inner.reason = Some("capture deadline reached".to_string());
                if !inner.release_attempted {
                    inner.release_attempted = true;
                    inner.cleanup = Some(release_target(session, "capture deadline reached").await);
                }
                return false;
            }
            false
        }
        CaptureState::Frozen => {
            if tick.is_multiple_of(40) {
                let _ = check_frozen_revocation(server, session, inner).await;
                if inner.state == CaptureState::Closed {
                    return true;
                }
            }
            if inner.expire_read_window(now) {
                session.clear_retained_caches();
                return true;
            }
            false
        }
        CaptureState::Closed => true,
    }
}

async fn status_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let session = require_session(server, req)?;
    let mut inner = session.inner.lock().await;
    let refresh = refresh_session(server, &session, &mut inner).await;
    let data = session.describe_state(&inner, Instant::now());
    let warnings = match refresh {
        Ok(()) => Vec::new(),
        Err(error) => {
            let code = error
                .data
                .as_ref()
                .and_then(|data| data.get("error_type"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if matches!(
                code.as_deref(),
                Some("authorization_invalidated" | "authorization_revoked" | "plugin_incompatible")
            ) {
                // Status still reports the terminal state and cleanup evidence.
                vec![error.message.to_string()]
            } else {
                return Err(error);
            }
        }
    };
    tool_result(envelope(
        json!({
            "session_id": session.id,
            "mcp_session_id": session.mcp_session_id,
            "handle_id": session.handle_id,
            "connection_id": session.connection.connection_id,
        }),
        data,
        warnings,
        None,
    ))
}

async fn stop_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let session = require_session(server, req)?;
    let mut inner = session.inner.lock().await;
    if session.is_invalidated() {
        let (reason, code) = session.invalidate_reason().unwrap_or_else(|| {
            (
                "authorization invalidated".to_string(),
                "authorization_invalidated",
            )
        });
        inner.state = CaptureState::Closed;
        inner.read_deadline = None;
        inner.reason = Some(reason.clone());
        inner.cleared = true;
        inner.clear_data();
        if !inner.release_attempted {
            inner.release_attempted = true;
            inner.cleanup = Some(release_target(&session, &reason).await);
        }
        return Err(denied(
            code,
            "capture authorization is no longer valid; the session was closed",
            json!({
                "session_id": session.id,
                "cleanup": inner.cleanup,
            }),
        ));
    }
    // Refresh first so target-side local stop/revoke and deadlines are honored
    // before the caller's stop request.
    if inner.state == CaptureState::Recording {
        match refresh_session(server, &session, &mut inner).await {
            Ok(()) => {}
            Err(error)
                if error
                    .data
                    .as_ref()
                    .and_then(|data| data.get("error_type"))
                    .and_then(Value::as_str)
                    == Some("authorization_revoked") =>
            {
                return Err(error);
            }
            Err(_) => {}
        }
    }
    let already_stopped = inner.state != CaptureState::Recording;
    if inner.state == CaptureState::Recording {
        let _ = pull_target(&session, &mut inner).await;
        let now = Instant::now();
        inner.state = CaptureState::Frozen;
        let remaining = session
            .authorization_deadline()
            .saturating_duration_since(now)
            .min(Duration::from_millis(READ_GRACE_MS));
        inner.read_deadline = Some(now + remaining);
        inner.reason = Some("stopped by caller".to_string());
        if !inner.release_attempted {
            inner.release_attempted = true;
            inner.cleanup = Some(release_target(&session, "stopped by caller").await);
        }
    }
    let data = session.describe_state(&inner, Instant::now());
    let mut warnings = Vec::new();
    if already_stopped {
        warnings.push("stop is idempotent; the session was already stopped or closed".to_string());
    }
    if let Some(cleanup) = &inner.cleanup
        && cleanup.status != "confirmed"
    {
        warnings.push(format!(
            "target cleanup is {} and is not reported as confirmed released",
            cleanup.status
        ));
    }
    tool_result(envelope(
        json!({
            "session_id": session.id,
            "mcp_session_id": session.mcp_session_id,
            "handle_id": session.handle_id,
            "connection_id": session.connection.connection_id,
        }),
        json!({
            "session_id": session.id,
            "handle_id": session.handle_id,
            "stopped": inner.state != CaptureState::Recording,
            "already_stopped": already_stopped,
            "state": inner.state.as_str(),
            "cleanup": inner.cleanup,
            "retained_until": data.get("retained_until").cloned().unwrap_or(Value::Null),
            "details": data,
        }),
        warnings,
        None,
    ))
}

async fn clear_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let session = require_session(server, req)?;
    let mut inner = session.inner.lock().await;
    let already_cleared = inner.cleared;
    if inner.state == CaptureState::Recording {
        inner.state = CaptureState::Closed;
        inner.read_deadline = None;
        inner.reason = Some("cleared by caller".to_string());
        if !inner.release_attempted {
            inner.release_attempted = true;
            inner.cleanup = Some(release_target(&session, "cleared by caller").await);
        }
    }
    inner.cleared = true;
    inner.clear_data();
    if inner.state != CaptureState::Recording && inner.state != CaptureState::Frozen {
        inner.state = CaptureState::Closed;
    } else {
        inner.state = CaptureState::Closed;
        inner.read_deadline = None;
    }
    if inner.reason.is_none() {
        inner.reason = Some("cleared by caller".to_string());
    }
    let mut warnings = Vec::new();
    if already_cleared {
        warnings.push("clear is irreversible; the session was already cleared".to_string());
    }
    if let Some(cleanup) = &inner.cleanup
        && cleanup.status != "confirmed"
    {
        warnings.push(format!(
            "target cleanup is {} and is not reported as confirmed released",
            cleanup.status
        ));
    }
    let cleanup = inner.cleanup.clone();
    let state = inner.state.as_str();
    drop(inner);
    session.clear_retained_caches();
    tool_result(envelope(
        json!({
            "session_id": session.id,
            "mcp_session_id": session.mcp_session_id,
            "handle_id": session.handle_id,
            "connection_id": session.connection.connection_id,
        }),
        json!({
            "session_id": session.id,
            "handle_id": session.handle_id,
            "cleared": !already_cleared,
            "already_cleared": already_cleared,
            "state": state,
            "cleanup": cleanup,
        }),
        warnings,
        None,
    ))
}

fn session_target(session: &RecordingSession) -> Value {
    json!({
        "session_id": session.id,
        "mcp_session_id": session.mcp_session_id,
        "handle_id": session.handle_id,
        "connection_id": session.connection.connection_id,
    })
}

fn timeline_denied(error: TimelineError) -> McpError {
    denied(error.code(), error.message(), error.data())
}

fn retained_until_value(inner: &RecordingInner, now: Instant) -> Value {
    inner
        .read_deadline
        .map(|deadline| {
            let remaining = deadline.saturating_duration_since(now);
            json!(
                (chrono::Utc::now() + chrono::Duration::milliseconds(remaining.as_millis() as i64))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            )
        })
        .unwrap_or(Value::Null)
}

fn wall_clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

async fn mark_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let session = require_session(server, req)?;
    let mut inner = session.inner.lock().await;
    if session.is_invalidated() {
        let (reason, code) = session.invalidate_reason().unwrap_or_else(|| {
            (
                "authorization invalidated".to_string(),
                "authorization_invalidated",
            )
        });
        close_monitor_session(&mut inner, reason.clone());
        if !inner.release_attempted {
            inner.release_attempted = true;
            inner.cleanup = Some(release_target(&session, &reason).await);
        }
        return Err(denied(
            code,
            "capture authorization is no longer valid",
            json!({ "session_id": session.id, "cleanup": inner.cleanup }),
        ));
    }
    refresh_session(server, &session, &mut inner).await?;
    if inner.state != CaptureState::Recording {
        return Err(denied(
            "not_recording",
            "markers require an active recording session",
            json!({ "session_id": session.id, "state": inner.state.as_str() }),
        ));
    }
    let raw_label = req
        .label
        .clone()
        .unwrap_or_else(|| "agent-marker".to_string());
    let label = super::truncate_string(raw_label.trim(), 256);
    let label = if label.is_empty() {
        "agent-marker".to_string()
    } else {
        label
    };
    let expected_seq = inner.timeline.next_seq() + 1;
    let marker_frame = session.capture_ui_frame(&mut inner, expected_seq);
    let mut marker = json!({
        "type": "marker",
        "origin": "agent",
        "source": "server",
        "label": label,
        "source_clock_ms": wall_clock_ms(),
    });
    if let Some(frame_id) = marker_frame
        && let Some(map) = marker.as_object_mut()
    {
        map.insert("ui_frame_id".to_string(), json!(frame_id));
    }
    let stored = inner.timeline.push(marker);
    let cursor = stored
        .get("receive_seq")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let summary = inner.summary();
    drop(inner);
    session.notify();
    tool_result(envelope(
        session_target(&session),
        json!({
            "session_id": session.id,
            "marked": true,
            "marker": stored,
            "cursor": cursor,
            "summary": summary,
        }),
        Vec::new(),
        None,
    ))
}

async fn wait_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let session = require_session(server, req)?;
    let until = normalize_wait_until(req.until.as_deref()).map_err(timeline_denied)?;
    let after = req.after.unwrap_or(0);
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(DEFAULT_WAIT_MS)
        .clamp(1, MAX_WAIT_MS);
    let started = Instant::now();
    let requested_deadline = started + Duration::from_millis(timeout_ms);
    let mut changes = session.changes.subscribe();
    loop {
        let mut inner = session.inner.lock().await;
        refresh_session(server, &session, &mut inner).await?;
        if let Some(matched) = inner.timeline.next_match(after, &until) {
            let cursor = matched
                .get("receive_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let state = inner.state.as_str();
            let summary = inner.summary();
            let retained_until = retained_until_value(&inner, Instant::now());
            drop(inner);
            return tool_result(envelope(
                session_target(&session),
                json!({
                    "session_id": session.id,
                    "matched": true,
                    "timed_out": false,
                    "event": matched,
                    "cursor": cursor,
                    "after": after,
                    "until": until,
                    "state": state,
                    "summary": summary,
                    "retained_until": retained_until,
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                }),
                Vec::new(),
                None,
            ));
        }
        let state = inner.state;
        let cursor = inner.timeline.next_seq();
        let reason = inner.reason.clone();
        let summary = inner.summary();
        let retained_until = retained_until_value(&inner, Instant::now());
        drop(inner);
        let now = Instant::now();
        if state != CaptureState::Recording {
            return tool_result(envelope(
                session_target(&session),
                json!({
                    "session_id": session.id,
                    "matched": false,
                    "timed_out": true,
                    "cursor": cursor,
                    "after": after,
                    "until": until,
                    "state": state.as_str(),
                    "reason": reason,
                    "summary": summary,
                    "retained_until": retained_until,
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                }),
                vec!["wait ended because the session is no longer recording".to_string()],
                None,
            ));
        }
        let authorization_remaining = session
            .authorization_deadline()
            .saturating_duration_since(now);
        let effective_deadline = requested_deadline.min(now + authorization_remaining);
        if now >= effective_deadline {
            return tool_result(envelope(
                session_target(&session),
                json!({
                    "session_id": session.id,
                    "matched": false,
                    "timed_out": true,
                    "cursor": cursor,
                    "after": after,
                    "until": until,
                    "state": state.as_str(),
                    "reason": reason,
                    "summary": summary,
                    "retained_until": retained_until,
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "timeout_ms": timeout_ms,
                }),
                Vec::new(),
                None,
            ));
        }
        let sleep_for =
            Duration::from_millis(50).min(effective_deadline.saturating_duration_since(now));
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() {
                    tokio::time::sleep(sleep_for).await;
                }
            }
            _ = tokio::time::sleep(sleep_for) => {}
        }
    }
}

async fn draft_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let session = require_session(server, req)?;
    prepare_stack_read(server, &session).await?;
    let from_seq = req.from_seq.unwrap_or(0);
    if let Some(to_seq) = req.to_seq
        && to_seq < from_seq
    {
        return Err(denied(
            "invalid_params",
            "draft to_seq must be greater than or equal to from_seq",
            json!({ "session_id": session.id, "from_seq": from_seq, "to_seq": to_seq }),
        ));
    }
    let (events, ui_frames, extra_gaps, target) = {
        let inner = session.inner.lock().await;
        let events = inner.timeline.entries().to_vec();
        let summary = inner.summary();
        let mut extra_gaps = Vec::new();
        let evicted_total = summary["evicted"]["total"].as_u64().unwrap_or(0);
        let evicted_from = summary["evicted"]["from_seq"].as_u64();
        let evicted_to = summary["evicted"]["to_seq"].as_u64();
        if evicted_total > 0 && evicted_to.is_none_or(|to| to >= from_seq) {
            extra_gaps.push(json!({
                "kind": "evicted_events",
                "reason": "requested draft range includes evicted timeline events",
                "evicted_total": evicted_total,
                "evicted_from_seq": evicted_from,
                "evicted_to_seq": evicted_to,
            }));
        }
        if let Some(first) = summary["first_receive_seq"].as_u64()
            && from_seq > 0
            && from_seq < first
        {
            extra_gaps.push(json!({
                "kind": "range_starts_before_retained",
                "reason": "requested range starts before the retained timeline range",
                "first_receive_seq": first,
                "from_seq": from_seq,
            }));
        }
        // Target-side overflow positions are expressed against the receive
        // anchor observed when Rust detected the loss. They block a draft only
        // when the requested range overlaps that position.
        for loss in &inner.target_losses {
            let anchor = loss
                .get("after_receive_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let overlaps = from_seq <= anchor && req.to_seq.is_none_or(|end| end > anchor);
            if overlaps {
                let mut gap = loss.clone();
                if let Some(map) = gap.as_object_mut() {
                    map.insert("kind".to_string(), json!("target_queue_overflow"));
                    map.insert(
                        "reason".to_string(),
                        json!("target-side queue dropped events at this receive position; the requested replay range is incomplete"),
                    );
                }
                extra_gaps.push(gap);
            }
        }
        let mut selected_ids: Vec<String> = Vec::new();
        let mut selected_frames: Vec<Value> = Vec::new();
        let mut referenced_missing = false;
        let mut range_has_events = false;
        for entry in &events {
            let seq = entry
                .get("receive_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if seq < from_seq || req.to_seq.is_some_and(|end| seq > end) {
                continue;
            }
            range_has_events = true;
            if let Some(frame_id) = entry.get("ui_frame_id").and_then(Value::as_str) {
                if selected_ids.iter().any(|id| id == frame_id) {
                    continue;
                }
                if let Some(frame) = inner.ui_frames.get(frame_id) {
                    selected_ids.push(frame_id.to_string());
                    selected_frames.push(frame.clone());
                } else {
                    referenced_missing = true;
                }
            }
        }
        // UI-only evidence without events uses frames anchored at a concrete
        // receive sequence. A frame observed after an explicit range end is
        // never borrowed for that range.
        for (frame_id, frame) in &inner.ui_frames {
            if selected_ids.iter().any(|id| id == frame_id) {
                continue;
            }
            let anchor = frame
                .get("captured_after_receive_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let in_range = match req.to_seq {
                Some(end) => anchor >= from_seq && anchor < end,
                None => anchor >= from_seq,
            };
            if in_range {
                selected_ids.push(frame_id.clone());
                selected_frames.push(frame.clone());
            }
        }
        selected_frames.sort_by_key(|frame| {
            (
                frame
                    .get("captured_after_receive_seq")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                frame
                    .get("ui_frame_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        });
        selected_frames.truncate(8);
        if referenced_missing {
            extra_gaps.push(json!({
                "kind": "ui_frame_evicted",
                "reason": "a UI frame referenced by a selected event was evicted or is unavailable",
            }));
        }
        if session.scopes.contains(&CaptureScope::Ui)
            && selected_frames.is_empty()
            && range_has_events
        {
            extra_gaps.push(json!({
                "kind": "ui_frame_missing",
                "reason": "no trusted complete UI frame was captured within the requested range",
            }));
        }
        let target = json!({
            "connection_id": session.connection.connection_id,
            "generation": session.connection.generation,
            "address": session.target,
            "identity": session.identity,
        });
        (events, selected_frames, extra_gaps, target)
    };
    let built = build_replay_draft(
        &session.id,
        &target,
        session.filters.as_ref(),
        &events,
        &ui_frames,
        (from_seq, req.to_seq),
        extra_gaps,
    );
    let stored = built.stored.clone();
    {
        let mut drafts = session
            .drafts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if drafts.len() >= 64
            && let Some(first) = drafts.keys().next().cloned()
        {
            drafts.remove(&first);
        }
        drafts.insert(stored.draft_hash.clone(), stored.clone());
    }
    let mut warnings = Vec::new();
    if !stored.gaps.is_empty() {
        warnings.push(
            "draft contains gaps; gaps must be reviewed and block automatic replay execution"
                .to_string(),
        );
    }
    if !built.candidate_assertions.is_empty() {
        warnings.push(
            "draft includes candidate UI assertions derived from a captured trusted fixture marker; review them before execution"
                .to_string(),
        );
    }
    tool_result(envelope(
        session_target(&session),
        json!({
            "session_id": session.id,
            "draft_hash": stored.draft_hash,
            "steps": stored.steps,
            "step_events": built.step_events,
            "gaps": stored.gaps,
            "required_confirmations": stored.required_confirmations,
            "auto_executable": stored.auto_executable,
            "candidate_assertions": built.candidate_assertions,
            "ui_evidence": built.ui_evidence,
            "capture_config_digest": built.capture_config_digest,
            "from_seq": stored.from_seq,
            "to_seq": stored.to_seq,
            "config_digest_source": "pass the executing experiment plan trust_digest as draft.config_digest",
        }),
        warnings,
        None,
    ))
}

async fn read_session(
    server: &NeovimMcpServer,
    req: &DebugSessionRequest,
) -> Result<CallToolResult, McpError> {
    let session = require_session(server, req)?;
    let filter = ReadFilter::parse(&req.filters).map_err(timeline_denied)?;
    let mut inner = session.inner.lock().await;
    refresh_session(server, &session, &mut inner).await?;
    if inner.state == CaptureState::Closed || inner.cleared {
        let expired = inner
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("read deadline"));
        let (code, message) = if expired {
            (
                "authorization_expired",
                "the read-only window for this capture session has expired",
            )
        } else {
            (
                "session_closed",
                "this capture session is closed or was cleared and cannot be read",
            )
        };
        return Err(denied(
            code,
            message,
            json!({
                "session_id": session.id,
                "state": inner.state.as_str(),
                "reason": inner.reason,
                "cleanup": inner.cleanup,
            }),
        ));
    }
    let page = inner
        .timeline
        .read(
            &session.id,
            req.cursor.as_deref(),
            req.around_event,
            req.limit,
            &filter,
        )
        .map_err(timeline_denied)?;
    let limit = req
        .limit
        .unwrap_or(DEFAULT_READ_LIMIT)
        .clamp(1, MAX_READ_LIMIT);
    let state = inner.state.as_str();
    let summary = inner.summary();
    let (available_from, available_to) = inner.timeline.available_range();
    let available_from = (!inner.timeline.entries().is_empty()).then_some(available_from);
    let available_to = (!inner.timeline.entries().is_empty()).then_some(available_to);
    let retained_until = retained_until_value(&inner, Instant::now());
    let events = page.records.clone();
    let data = json!({
        "session_id": session.id,
        "state": state,
        "summary": summary,
        "events": events,
        "next_cursor": page.next_cursor,
        "around_event": page.around_event,
        "total_matching": page.total_matching,
        "upper_seq": page.upper_seq,
        "truncated_record": page.truncated_record,
        "filter": page.filter_signature,
        "available": { "from": available_from, "to": available_to },
        "retained_until": retained_until,
        "cleared": inner.cleared,
        "sources": session.source_summary(),
    });
    let page_info = json!({
        "returned": page.records.len(),
        "limit": limit,
        "total_matching": page.total_matching,
        "next_cursor": page.next_cursor,
        "upper_seq": page.upper_seq,
        "around_event": page.around_event,
    });
    let warnings = if page.truncated_record {
        vec!["a record exceeded the page budget and was shortened".to_string()]
    } else {
        Vec::new()
    };
    drop(inner);
    tool_result(envelope(
        session_target(&session),
        data,
        warnings,
        Some(page_info),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frozen_read_deadline_clears_all_cached_evidence_without_requests() {
        let mut inner = RecordingInner {
            state: CaptureState::Frozen,
            read_deadline: Some(Instant::now() - Duration::from_millis(1)),
            cleanup: None,
            reason: Some("stopped".to_string()),
            cleared: false,
            release_attempted: true,
            timeline: Timeline::new(),
            next_source_seq: 7,
            target_dropped: json!({"total": 3, "by_type": {"marker": 3}}),
            target_losses: vec![json!({"kind": "target_queue_overflow"})],
            last_target_dropped_total: 3,
            ui_frames: BTreeMap::from([(
                "ui-000001".to_string(),
                json!({"ui_frame_id": "ui-000001", "lines": ["REGRESSION:x"]}),
            )]),
            ui_frame_counter: 1,
            gaps: vec![json!({"channel": "capture_queue", "reason": "target_queue_overflow"})],
            coverage: None,
            queue: None,
        };
        inner.timeline.push(json!({"type": "marker", "label": "x"}));
        assert!(!inner.ui_frames.is_empty());
        assert!(inner.expire_read_window(Instant::now()));
        assert_eq!(inner.state, CaptureState::Closed);
        assert!(inner.cleared);
        assert!(inner.timeline.entries().is_empty());
        assert!(inner.gaps.is_empty());
        assert!(inner.target_losses.is_empty());
        assert!(inner.ui_frames.is_empty());
        assert!(inner.read_deadline.is_none());
        assert_eq!(inner.reason.as_deref(), Some("read deadline reached"));

        let mut alive = RecordingInner {
            state: CaptureState::Frozen,
            read_deadline: Some(Instant::now() + Duration::from_secs(60)),
            cleanup: None,
            reason: None,
            cleared: false,
            release_attempted: true,
            timeline: Timeline::new(),
            next_source_seq: 0,
            target_dropped: json!({"total": 0}),
            target_losses: Vec::new(),
            last_target_dropped_total: 0,
            ui_frames: BTreeMap::new(),
            ui_frame_counter: 0,
            gaps: Vec::new(),
            coverage: None,
            queue: None,
        };
        alive.timeline.push(json!({"type": "marker"}));
        assert!(!alive.expire_read_window(Instant::now()));
        assert_eq!(alive.state, CaptureState::Frozen);
        assert_eq!(alive.timeline.entries().len(), 1);
    }
}
