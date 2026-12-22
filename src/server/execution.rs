//! Monitored Lua executions: admission, original-request ownership, prompt
//! observation, and bounded status queries (KTD2, KTD3, KTD5).
//!
//! The registry is private to one MCP session. A monitored call reserves one
//! slot before it is sent, keeps the original RPC owned by a task for the full
//! deadline, and exposes revisions through a watch channel so waiters never
//! miss an update. Results stay in memory only and are bounded in size.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use dashmap::DashMap;
use rmcp::ErrorData as McpError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep_until};

use crate::neovim::NeovimError;
use crate::server::core::{ConnectionRecord, SharedNeovimClient};
use crate::server::debug::recording::drain_for_exec_lua_session;
use crate::server::debug::session::DebugSession;
use crate::server::lua_tools::convert_nvim_value_to_json;
use crate::server::tools::interpret_editor_mode;

/// Maximum records retained per MCP session.
pub const MAX_RECORDS_PER_SESSION: usize = 16;
/// How long a terminal record stays readable.
pub const TERMINAL_RETENTION: Duration = Duration::from_secs(5 * 60);
/// Maximum serialized result retained for one execution.
pub const MAX_RESULT_BYTES: usize = 1024 * 1024;
/// Maximum time the initial monitored tool call waits before returning state.
pub const INITIAL_RETURN_BUDGET: Duration = Duration::from_secs(2);
/// Maximum monitored timeout.
pub const MAX_TIMEOUT_MS: u64 = 600_000;
/// Maximum single status wait.
pub const MAX_STATUS_WAIT_MS: u64 = 30_000;
/// Fast probe budget.
pub const PROBE_BUDGET: Duration = Duration::from_millis(200);
/// Delay before the first probe of a monitored execution.
pub const FIRST_PROBE_DELAY: Duration = Duration::from_millis(500);
/// Interval between routine probe samples.
pub const PROBE_INTERVAL: Duration = Duration::from_millis(500);
/// Interval for confirming a suspected prompt.
pub const CONFIRM_INTERVAL: Duration = Duration::from_millis(100);

/// Explicit interaction handling for a monitored `exec_lua`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionMode {
    /// Observe the editor and wake waiters without sending input.
    Observe,
    /// Request guarded dismissal when the local grants also allow it.
    AutoDismiss,
}

impl InteractionMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "observe" => Some(InteractionMode::Observe),
            "auto_dismiss" => Some(InteractionMode::AutoDismiss),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            InteractionMode::Observe => "observe",
            InteractionMode::AutoDismiss => "auto_dismiss",
        }
    }
}

/// Result format requested by `exec_lua`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultFormat {
    /// Prefer native JSON; fall back to Debug text with metadata when the
    /// RPC value cannot be represented as JSON.
    Auto,
    Debug,
    Json,
}

impl ResultFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(ResultFormat::Auto),
            "debug" => Some(ResultFormat::Debug),
            "json" => Some(ResultFormat::Json),
            _ => None,
        }
    }
}

/// Lifecycle state exposed for one execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Running,
    WaitingForInput,
    Succeeded,
    LuaError,
    ConversionFailed,
    ResultUnknown,
    Unavailable,
}

impl ExecutionStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            ExecutionStatus::Succeeded
                | ExecutionStatus::LuaError
                | ExecutionStatus::ConversionFailed
                | ExecutionStatus::ResultUnknown
        )
    }
}

/// Coherent snapshot of one execution state.
#[derive(Debug, Clone)]
pub struct ExecutionSnapshot {
    pub execution_id: String,
    pub connection_id: String,
    pub generation: u64,
    pub revision: u64,
    pub status: ExecutionStatus,
    pub interaction: InteractionMode,
    pub editor: Option<Value>,
    pub action: Value,
    pub result: Option<Value>,
    pub result_format: Option<String>,
    pub fallback_reason: Option<String>,
    pub error: Option<Value>,
    pub error_type: Option<String>,
    pub terminal_at: Option<Instant>,
}

#[derive(Debug, Clone)]
pub(crate) struct SnapshotInner {
    revision: u64,
    status: ExecutionStatus,
    editor: Option<Value>,
    action: Value,
    result: Option<Value>,
    result_format: Option<String>,
    fallback_reason: Option<String>,
    error: Option<Value>,
    error_type: Option<String>,
    terminal_at: Option<Instant>,
}

fn default_action() -> Value {
    json!({
        "attempted": false,
        "performed": false,
        "reason": "not_attempted",
        "source": "none",
    })
}

/// One monitored execution. The original RPC is owned by the execution task;
/// subscribers only observe snapshots through the watch channel.
pub struct ExecutionRecord {
    execution_id: String,
    connection_id: String,
    generation: u64,
    interaction: InteractionMode,
    started: Instant,
    deadline: Instant,
    auto_allowed: AtomicBool,
    cancelled: AtomicBool,
    cancel_notify: Notify,
    abort: StdMutex<Option<AbortHandle>>,
    inner: StdMutex<SnapshotInner>,
    tx: watch::Sender<ExecutionSnapshot>,
}

impl ExecutionRecord {
    fn new(
        execution_id: String,
        connection_id: String,
        generation: u64,
        interaction: InteractionMode,
        started: Instant,
        timeout: Duration,
    ) -> Self {
        let inner = SnapshotInner {
            revision: 1,
            status: ExecutionStatus::Running,
            editor: None,
            action: default_action(),
            result: None,
            result_format: None,
            fallback_reason: None,
            error: None,
            error_type: None,
            terminal_at: None,
        };
        let initial = ExecutionSnapshot {
            execution_id: execution_id.clone(),
            connection_id: connection_id.clone(),
            generation,
            revision: inner.revision,
            status: inner.status,
            interaction,
            editor: None,
            action: inner.action.clone(),
            result: None,
            result_format: None,
            fallback_reason: None,
            error: None,
            error_type: None,
            terminal_at: None,
        };
        let (tx, _) = watch::channel(initial);
        Self {
            execution_id,
            connection_id,
            generation,
            interaction,
            started,
            deadline: started + timeout,
            auto_allowed: AtomicBool::new(true),
            cancelled: AtomicBool::new(false),
            cancel_notify: Notify::new(),
            abort: StdMutex::new(None),
            inner: StdMutex::new(inner),
            tx,
        }
    }

    pub fn execution_id(&self) -> &str {
        &self.execution_id
    }

    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn interaction(&self) -> InteractionMode {
        self.interaction
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn remaining_ms(&self) -> u64 {
        self.deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64
    }

    fn snapshot_from_inner(&self, inner: &SnapshotInner) -> ExecutionSnapshot {
        ExecutionSnapshot {
            execution_id: self.execution_id.clone(),
            connection_id: self.connection_id.clone(),
            generation: self.generation,
            revision: inner.revision,
            status: inner.status,
            interaction: self.interaction,
            editor: inner.editor.clone(),
            action: inner.action.clone(),
            result: inner.result.clone(),
            result_format: inner.result_format.clone(),
            fallback_reason: inner.fallback_reason.clone(),
            error: inner.error.clone(),
            error_type: inner.error_type.clone(),
            terminal_at: inner.terminal_at,
        }
    }

    pub fn snapshot(&self) -> ExecutionSnapshot {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.snapshot_from_inner(&inner)
    }

    pub fn subscribe(&self) -> watch::Receiver<ExecutionSnapshot> {
        self.tx.subscribe()
    }

    fn publish(&self, inner: &mut SnapshotInner) -> ExecutionSnapshot {
        inner.revision = inner.revision.saturating_add(1);
        let snapshot = self.snapshot_from_inner(inner);
        self.tx.send_replace(snapshot.clone());
        snapshot
    }

    /// Seed the preflight editor sample before the execution task starts.
    pub fn seed_editor(&self, sample: Value) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.status == ExecutionStatus::Unavailable || inner.status.is_terminal() {
            return;
        }
        inner.editor = Some(sample);
    }

    /// Apply a probe sample. Same-mode samples refresh the evidence timestamp
    /// without bumping the revision; state, kind or action changes wake waiters.
    pub fn apply_sample(
        &self,
        sample: Value,
        status: Option<ExecutionStatus>,
        action: Option<Value>,
    ) -> ExecutionSnapshot {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.status == ExecutionStatus::Unavailable || inner.status.is_terminal() {
            return self.snapshot_from_inner(&inner);
        }
        let sample_changed = editor_evidence_changed(inner.editor.as_ref(), &sample);
        let mut changed = sample_changed;
        inner.editor = Some(sample);
        if let Some(status) = status
            && inner.status != status
            && !inner.status.is_terminal()
            && inner.status != ExecutionStatus::Unavailable
        {
            inner.status = status;
            changed = true;
        }
        if let Some(action) = action
            && inner.action.get("reason").and_then(Value::as_str) == Some("not_attempted")
        {
            inner.action = action;
            changed = true;
        }
        if changed {
            self.publish(&mut inner)
        } else {
            self.snapshot_from_inner(&inner)
        }
    }

    /// Replace the action evidence once, if no action has been attempted yet.
    pub fn set_action_once(&self, action: Value) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.status == ExecutionStatus::Unavailable || inner.status.is_terminal() {
            return false;
        }
        if inner.action.get("reason").and_then(Value::as_str) != Some("not_attempted") {
            return false;
        }
        inner.action = action;
        self.publish(&mut inner);
        true
    }

    pub fn auto_allowed(&self) -> bool {
        self.auto_allowed.load(Ordering::SeqCst)
    }

    pub fn revoke_auto(&self, reason: &str) {
        if !self.auto_allowed.swap(false, Ordering::SeqCst) {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.status == ExecutionStatus::Unavailable || inner.status.is_terminal() {
            return;
        }
        let mut changed = false;
        if let Some(object) = inner.action.as_object_mut() {
            let attempted = object
                .get("attempted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let performed = object
                .get("performed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !attempted && !performed {
                object.insert("reason".to_string(), json!(reason));
                object.insert("source".to_string(), json!("request_cancellation"));
                changed = true;
            }
        }
        if changed {
            self.publish(&mut inner);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        loop {
            let notified = self.cancel_notify.notified();
            if self.cancelled.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    pub fn set_abort_handle(&self, handle: AbortHandle) {
        let mut slot = self
            .abort
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.cancelled.load(Ordering::SeqCst) {
            handle.abort();
        } else {
            *slot = Some(handle);
        }
    }

    /// Cancel the owning task and wake every waiter with an unavailable state.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel_notify.notify_waiters();
        if let Some(handle) = self
            .abort
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            handle.abort();
        }
    }

    /// Replace action evidence after an attempted dismissal. Terminal status
    /// and result are untouched; an invalidated record is never modified.
    pub fn update_action_result(&self, action: Value) -> ExecutionSnapshot {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.status == ExecutionStatus::Unavailable {
            return self.snapshot_from_inner(&inner);
        }
        inner.action = action;
        self.publish(&mut inner)
    }

    /// Write the single terminal state. Later terminal writes are ignored.
    pub(crate) fn finish(&self, mutate: impl FnOnce(&mut SnapshotInner)) -> ExecutionSnapshot {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.status == ExecutionStatus::Unavailable || inner.status.is_terminal() {
            return self.snapshot_from_inner(&inner);
        }
        mutate(&mut inner);
        if inner.terminal_at.is_none() {
            inner.terminal_at = Some(Instant::now());
        }
        self.publish(&mut inner)
    }

    /// Mark the record unavailable and clear retained sensitive output.
    pub fn mark_unavailable(&self, reason: &str) -> ExecutionSnapshot {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.status = ExecutionStatus::Unavailable;
        inner.editor = None;
        inner.result = None;
        inner.result_format = None;
        inner.fallback_reason = None;
        inner.action = json!({
            "attempted": false,
            "performed": false,
            "reason": reason,
            "source": "none",
        });
        inner.error = Some(json!({
            "error_type": "execution_unavailable",
            "message": reason,
        }));
        inner.error_type = Some("execution_unavailable".to_string());
        inner.terminal_at = Some(Instant::now());
        self.publish(&mut inner)
    }

    pub fn response_payload(&self, snapshot: ExecutionSnapshot) -> Value {
        let mut payload = json!({
            "execution_id": snapshot.execution_id,
            "connection_id": snapshot.connection_id,
            "generation": snapshot.generation,
            "revision": snapshot.revision,
            "status": snapshot.status,
            "interaction": snapshot.interaction,
            "elapsed_ms": self.elapsed_ms(),
            "remaining_ms": self.remaining_ms(),
            "editor": snapshot.editor,
            "action": snapshot.action,
        });
        if let Some(result) = snapshot.result {
            payload["result"] = result;
        }
        if let Some(result_format) = snapshot.result_format {
            payload["result_format"] = json!(result_format);
        }
        if let Some(fallback_reason) = snapshot.fallback_reason {
            payload["fallback_reason"] = json!(fallback_reason);
        }
        if let Some(error) = snapshot.error {
            payload["error"] = error;
        }
        if let Some(error_type) = snapshot.error_type {
            payload["error_type"] = json!(error_type);
        }
        if snapshot.terminal_at.is_some() {
            payload["terminal"] = json!(true);
        }
        payload
    }

    pub fn list_entry(&self) -> Value {
        let snapshot = self.snapshot();
        json!({
            "execution_id": snapshot.execution_id,
            "revision": snapshot.revision,
            "status": snapshot.status,
            "interaction": snapshot.interaction,
            "elapsed_ms": self.elapsed_ms(),
            "remaining_ms": self.remaining_ms(),
            "terminal": snapshot.terminal_at.is_some(),
        })
    }
}

fn editor_evidence_changed(previous: Option<&Value>, next: &Value) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    for key in ["status", "source", "mode", "blocking", "reason"] {
        if previous.get(key) != next.get(key) {
            return true;
        }
    }
    let previous_kind = previous
        .get("interpretation")
        .and_then(|value| value.get("kind"));
    let next_kind = next
        .get("interpretation")
        .and_then(|value| value.get("kind"));
    previous_kind != next_kind
}

/// Stable hint type for Lua's previous-module-load failure.
pub const LUA_MODULE_LOAD_FAILED: &str = "lua_module_load_failed";
const LUA_MODULE_LOAD_FEATURE: &str = "loop or previous error loading module";
const LUA_MODULE_LOAD_ADVICE: &str = "Lua reported a previous module load failure, so the original exception was replaced. Find the first failing load (its original error), check dependency initialization order, and look for circular require() calls before loading the module again.";
const MAX_HINT_MODULE_CHARS: usize = 256;

/// Recognize Lua's `loop or previous error loading module` signature and
/// return the structured hint. The module name is included only when it can
/// be extracted reliably from the quoted name after the signature.
pub fn lua_module_load_hint(message: &str) -> Option<Value> {
    let feature_at = message.find(LUA_MODULE_LOAD_FEATURE)?;
    let mut hint = json!({
        "type": LUA_MODULE_LOAD_FAILED,
        "advice": LUA_MODULE_LOAD_ADVICE,
    });
    if let Some(module) =
        extract_module_name(&message[feature_at + LUA_MODULE_LOAD_FEATURE.len()..])
    {
        hint["module"] = json!(module);
    }
    Some(hint)
}

fn extract_module_name(rest: &str) -> Option<String> {
    let rest = rest.trim_start().strip_prefix('\'')?;
    let end = rest.find('\'')?;
    let module = &rest[..end];
    if module.is_empty()
        || module.chars().count() > MAX_HINT_MODULE_CHARS
        || module.chars().any(char::is_control)
    {
        return None;
    }
    Some(module.to_string())
}

/// Error returned when a new monitored call cannot be admitted.
#[derive(Debug, Clone)]
pub struct ReserveError {
    pub kind: &'static str,
    pub message: String,
}

/// Session-scoped execution records and active reservations.
pub struct ExecutionRegistry {
    inner: StdMutex<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    records: HashMap<String, Arc<ExecutionRecord>>,
    active: HashMap<(String, u64), String>,
    next_id: u64,
}

impl Default for ExecutionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ExecutionRegistry {
    pub fn new() -> Self {
        Self {
            inner: StdMutex::new(RegistryInner::default()),
        }
    }

    fn prune_locked(inner: &mut RegistryInner, now: Instant) {
        let expired: Vec<String> = inner
            .records
            .iter()
            .filter_map(|(id, record)| {
                let snapshot = record.snapshot();
                if snapshot.status == ExecutionStatus::Unavailable {
                    return Some(id.clone());
                }
                let terminal_age = snapshot
                    .terminal_at
                    .map(|at| now.saturating_duration_since(at));
                if snapshot.status.is_terminal()
                    && terminal_age.is_some_and(|age| age >= TERMINAL_RETENTION)
                {
                    return Some(id.clone());
                }
                None
            })
            .collect();
        for id in expired {
            if let Some(record) = inner.records.remove(&id) {
                let key = (record.connection_id.clone(), record.generation);
                if inner.active.get(&key).map(String::as_str) == Some(id.as_str()) {
                    inner.active.remove(&key);
                }
            }
        }
    }

    /// Atomically reserve one execution slot and the target's active position.
    pub fn reserve(
        &self,
        connection_id: &str,
        generation: u64,
        interaction: InteractionMode,
        started: Instant,
        timeout: Duration,
    ) -> Result<Arc<ExecutionRecord>, ReserveError> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::prune_locked(&mut inner, Instant::now());
        let key = (connection_id.to_string(), generation);
        if let Some(active_id) = inner.active.get(&key) {
            return Err(ReserveError {
                kind: "execution_active",
                message: format!(
                    "an execution is already active for this connection target: {active_id}"
                ),
            });
        }
        if inner.records.len() >= MAX_RECORDS_PER_SESSION {
            return Err(ReserveError {
                kind: "capacity_exhausted",
                message: format!(
                    "at most {MAX_RECORDS_PER_SESSION} execution records are kept per session; wait for an older record to expire"
                ),
            });
        }
        let next = inner.next_id.saturating_add(1);
        inner.next_id = next;
        let execution_id = format!("exec-{next}");
        let record = Arc::new(ExecutionRecord::new(
            execution_id.clone(),
            connection_id.to_string(),
            generation,
            interaction,
            started,
            timeout,
        ));
        inner
            .records
            .insert(execution_id.clone(), Arc::clone(&record));
        inner.active.insert(key, execution_id);
        Ok(record)
    }

    /// Remove an admission that failed preflight before any Lua was sent.
    pub fn release_reservation(&self, execution_id: &str) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(record) = inner.records.remove(execution_id) {
            let key = (record.connection_id.clone(), record.generation);
            if inner.active.get(&key).map(String::as_str) == Some(execution_id) {
                inner.active.remove(&key);
            }
        }
    }

    /// Write the single terminal state and release the target's active slot.
    pub(crate) fn complete(
        &self,
        record: &Arc<ExecutionRecord>,
        mutate: impl FnOnce(&mut SnapshotInner),
    ) -> ExecutionSnapshot {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let key = (record.connection_id.clone(), record.generation);
            if inner.active.get(&key).map(String::as_str) == Some(record.execution_id.as_str()) {
                inner.active.remove(&key);
            }
        }
        record.finish(mutate)
    }

    pub fn lookup(&self, execution_id: &str) -> Option<Arc<ExecutionRecord>> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::prune_locked(&mut inner, Instant::now());
        inner.records.get(execution_id).cloned()
    }

    pub fn list(&self, connection_id: &str, generation: u64) -> Vec<Arc<ExecutionRecord>> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self::prune_locked(&mut inner, Instant::now());
        let mut records: Vec<Arc<ExecutionRecord>> = inner
            .records
            .values()
            .filter(|record| {
                record.connection_id == connection_id && record.generation == generation
            })
            .cloned()
            .collect();
        records.sort_by_key(|record| record.execution_id.clone());
        records
    }

    /// Disconnect, replacement or session teardown revokes actions and clears
    /// records for the matching connection (and generation when given).
    pub fn invalidate_connection(&self, connection_id: &str, generation: Option<u64>) {
        let removed: Vec<Arc<ExecutionRecord>> = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ids: Vec<String> = inner
                .records
                .iter()
                .filter(|(_, record)| {
                    record.connection_id == connection_id
                        && generation.is_none_or(|generation| record.generation == generation)
                })
                .map(|(id, _)| id.clone())
                .collect();
            let mut removed = Vec::new();
            for id in ids {
                if let Some(record) = inner.records.remove(&id) {
                    let key = (record.connection_id.clone(), record.generation);
                    if inner.active.get(&key).map(String::as_str) == Some(id.as_str()) {
                        inner.active.remove(&key);
                    }
                    removed.push(record);
                }
            }
            removed
        };
        for record in removed {
            record.mark_unavailable("connection was removed or replaced");
            record.cancel();
        }
    }
}

impl Drop for ExecutionRegistry {
    fn drop(&mut self) {
        let records: Vec<Arc<ExecutionRecord>> = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .records
            .values()
            .cloned()
            .collect();
        for record in records {
            record.cancel();
        }
    }
}

/// Disarmable guard: dropping the initial MCP request future revokes the
/// automatic permission of the execution it started.
pub struct InitialRequestGuard {
    record: Arc<ExecutionRecord>,
    armed: bool,
}

impl InitialRequestGuard {
    pub fn new(record: Arc<ExecutionRecord>) -> Self {
        Self {
            record,
            armed: true,
        }
    }

    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InitialRequestGuard {
    fn drop(&mut self) {
        if self.armed {
            self.record
                .revoke_auto("initial request was cancelled before it received the identifier");
        }
    }
}

struct AbortOnDrop(Option<AbortHandle>);

impl AbortOnDrop {
    fn new(handle: AbortHandle) -> Self {
        Self(Some(handle))
    }

    fn abort(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Everything owned by one monitored execution task.
pub struct ExecutionTask {
    pub registry: Arc<ExecutionRegistry>,
    pub record: Arc<ExecutionRecord>,
    pub client: SharedNeovimClient,
    pub nvim_clients: Arc<DashMap<String, ConnectionRecord>>,
    pub debug_session: Arc<DebugSession>,
    pub code: String,
    pub format: ResultFormat,
    pub deadline: Instant,
    pub prompt_recovery_grant: bool,
}

/// Spawn the owning task for a monitored execution.
pub fn spawn_execution(task: ExecutionTask) {
    let record = Arc::clone(&task.record);
    let handle = tokio::spawn(run_execution(task));
    record.set_abort_handle(handle.abort_handle());
}

async fn run_execution(task: ExecutionTask) {
    let ExecutionTask {
        registry,
        record,
        client,
        nvim_clients,
        debug_session,
        code,
        format,
        deadline,
        prompt_recovery_grant,
    } = task;
    if record.is_cancelled()
        || record.snapshot().status == ExecutionStatus::Unavailable
        || record.snapshot().status.is_terminal()
    {
        return;
    }

    let probe_task = tokio::spawn(probe_loop(ProbeTask {
        record: Arc::clone(&record),
        client: client.clone(),
        nvim_clients,
        prompt_recovery_grant,
    }));
    let mut probe_guard = AbortOnDrop::new(probe_task.abort_handle());

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        probe_guard.abort();
        let _ = probe_task.await;
        registry.complete(&record, |inner| {
            set_terminal(
                inner,
                ExecutionStatus::ResultUnknown,
                "timeout",
                "the original deadline was reached before Lua could be sent; not retried",
            );
        });
        return;
    }

    let call = client.execute_lua_bounded(&code, Vec::new(), remaining);
    tokio::pin!(call);
    let result = tokio::select! {
        biased;
        _ = record.cancelled() => None,
        result = &mut call => Some(result),
    };
    // Stop automatic actions before bounded completion work.
    probe_guard.abort();
    let _ = probe_task.await;
    let Some(result) = result else {
        return;
    };

    match result {
        Ok(value) => {
            drain_for_exec_lua_session(&debug_session, &record.connection_id, &client).await;
            match format_result(&value, format) {
                Ok(formatted) => {
                    if serialized_fits(&formatted.value, MAX_RESULT_BYTES) {
                        registry.complete(&record, |inner| {
                            inner.status = ExecutionStatus::Succeeded;
                            inner.result = Some(formatted.value);
                            inner.result_format = formatted.result_format.map(str::to_string);
                            inner.fallback_reason = formatted.fallback_reason.map(str::to_string);
                            inner.error = None;
                            inner.error_type = None;
                        });
                    } else {
                        registry.complete(&record, |inner| {
                            inner.status = ExecutionStatus::Succeeded;
                            inner.result = None;
                            inner.result_format = None;
                            inner.fallback_reason = None;
                            inner.error = Some(json!({
                                "error_type": "result_too_large",
                                "message": format!("the serialized result exceeded {MAX_RESULT_BYTES} bytes and was not retained"),
                                "status": "succeeded",
                            }));
                            inner.error_type = Some("result_too_large".to_string());
                        });
                    }
                }
                Err(message) => {
                    registry.complete(&record, |inner| {
                        set_terminal(
                            inner,
                            ExecutionStatus::ConversionFailed,
                            "conversion_error",
                            &bounded_message(&message, 64 * 1024),
                        );
                    });
                }
            }
        }
        Err(NeovimError::Api(message)) => {
            let bounded = bounded_message(&message, 64 * 1024);
            let hint = lua_module_load_hint(&message);
            registry.complete(&record, |inner| {
                set_terminal(inner, ExecutionStatus::LuaError, "lua_error", &bounded);
                if let Some(hint) = hint
                    && let Some(error) = inner.error.as_mut().and_then(Value::as_object_mut)
                {
                    error.insert("hint".to_string(), hint);
                }
            });
        }
        Err(NeovimError::Timeout(message)) => {
            registry.complete(&record, |inner| {
                set_terminal(
                    inner,
                    ExecutionStatus::ResultUnknown,
                    "timeout",
                    &format!(
                        "original deadline reached; the result is unknown and the Lua code may still run in Neovim; not retried ({message})"
                    ),
                );
            });
        }
        Err(NeovimError::Connection(message)) => {
            registry.complete(&record, |inner| {
                set_terminal(
                    inner,
                    ExecutionStatus::ResultUnknown,
                    "connection_lost",
                    &format!(
                        "connection lost before the result was received; side effects are unknown and the Lua code was not retried ({message})"
                    ),
                );
            });
        }
        Err(NeovimError::Conversion(message)) => {
            registry.complete(&record, |inner| {
                set_terminal(
                    inner,
                    ExecutionStatus::ConversionFailed,
                    "conversion_error",
                    &bounded_message(&message, 64 * 1024),
                );
            });
        }
    }
}

const PROMPT_OBSERVE_LUA: &str = r#"
local ok, mod = pcall(require, "nvim-mcp.ui")
if not ok then
    return vim.json.encode({ plugin = "missing" })
end
if type(mod.prompt_observe) ~= "function" then
    return vim.json.encode({ plugin = "incompatible" })
end
local ok_call, result = pcall(mod.prompt_observe)
if not ok_call then
    return vim.json.encode({ plugin = "error" })
end
return vim.json.encode(result)
"#;

const PROMPT_CONSUME_LUA: &str = r#"
local params = vim.json.decode(...)
local ok, mod = pcall(require, "nvim-mcp.ui")
if not ok then
    return vim.json.encode({ performed = false, reason = "plugin_missing" })
end
if type(mod.prompt_consume) ~= "function" then
    return vim.json.encode({ performed = false, reason = "plugin_incompatible" })
end
local ok_call, result = pcall(mod.prompt_consume, params.expected)
if not ok_call then
    return vim.json.encode({ performed = false, reason = "plugin_error" })
end
return vim.json.encode(result)
"#;

#[derive(Clone)]
enum PluginPromptState {
    Missing,
    Incompatible,
    Error,
    Ready { granted: bool, identity: Value },
}

impl PluginPromptState {
    fn summary(&self) -> Value {
        match self {
            PluginPromptState::Missing => json!({"status": "missing"}),
            PluginPromptState::Incompatible => json!({"status": "incompatible"}),
            PluginPromptState::Error => json!({"status": "error"}),
            PluginPromptState::Ready { granted, identity } => json!({
                "status": "ready",
                "granted": granted,
                "version": "guarded_consume_v1",
                "mode": identity.get("mode"),
                "blocking": identity.get("blocking"),
            }),
        }
    }

    fn identity(&self) -> Option<&Value> {
        match self {
            PluginPromptState::Ready { identity, .. } => Some(identity),
            _ => None,
        }
    }

    fn stable_with(&self, other: &PluginPromptState) -> bool {
        match (self, other) {
            (PluginPromptState::Missing, PluginPromptState::Missing) => true,
            (PluginPromptState::Incompatible, PluginPromptState::Incompatible) => true,
            (
                PluginPromptState::Ready {
                    identity: a,
                    granted: ga,
                },
                PluginPromptState::Ready {
                    identity: b,
                    granted: gb,
                },
            ) => ga == gb && a == b,
            _ => false,
        }
    }
}

async fn observe_prompt(client: &SharedNeovimClient) -> PluginPromptState {
    let raw = client
        .execute_lua_bounded(PROMPT_OBSERVE_LUA, Vec::new(), Duration::from_millis(300))
        .await;
    let Ok(raw) = raw else {
        return PluginPromptState::Error;
    };
    let Some(text) = raw.as_str() else {
        return PluginPromptState::Incompatible;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return PluginPromptState::Incompatible;
    };
    if let Some(plugin) = value.get("plugin").and_then(Value::as_str) {
        return match plugin {
            "missing" => PluginPromptState::Missing,
            "incompatible" => PluginPromptState::Incompatible,
            _ => PluginPromptState::Error,
        };
    }
    if value.get("supported").and_then(Value::as_bool) != Some(true)
        || value.get("version").and_then(Value::as_str) != Some("guarded_consume_v1")
    {
        return PluginPromptState::Incompatible;
    }
    let Some(identity) = value.get("identity").cloned().filter(Value::is_object) else {
        return PluginPromptState::Incompatible;
    };
    let granted = value
        .get("granted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    PluginPromptState::Ready { granted, identity }
}

async fn consume_prompt(client: &SharedNeovimClient, expected: &Value) -> Value {
    let encoded = match serde_json::to_string(&json!({ "expected": expected })) {
        Ok(encoded) => encoded,
        Err(_) => {
            return json!({
                "attempted": true,
                "performed": false,
                "reason": "invalid_expected",
                "source": "plugin_guarded_consume",
            });
        }
    };
    let raw = client
        .execute_lua_bounded(
            PROMPT_CONSUME_LUA,
            vec![rmpv::Value::from(encoded)],
            Duration::from_millis(500),
        )
        .await;
    let result = match raw {
        Ok(raw) => raw
            .as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok()),
        Err(error) => {
            let reason = match error.kind() {
                "timeout" => "consume_outcome_unknown",
                "connection_lost" => "connection_lost",
                _ => "plugin_error",
            };
            Some(json!({"performed": false, "reason": reason}))
        }
    };
    let Some(result) = result else {
        return json!({
            "attempted": true,
            "performed": false,
            "reason": "consume_outcome_unknown",
            "source": "plugin_guarded_consume",
        });
    };
    let performed = result.get("performed").and_then(Value::as_bool) == Some(true);
    let reason = if performed {
        "consumed".to_string()
    } else {
        result
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("consume_refused")
            .to_string()
    };
    let mut action = json!({
        "attempted": true,
        "performed": performed,
        "reason": reason,
        "source": "plugin_guarded_consume",
        "sent": if performed { json!("enter") } else { Value::Null },
    });
    if let Some(identity) = expected.as_object() {
        action["prompt"] = json!({
            "mode": identity.get("mode"),
            "blocking": identity.get("blocking"),
            "input_seq": identity.get("input_seq"),
        });
    }
    action
}

struct PromptCandidate {
    mode: String,
    blocking: bool,
    first_seen: Instant,
    plugin: PluginPromptState,
}

struct ProbeTask {
    record: Arc<ExecutionRecord>,
    client: SharedNeovimClient,
    nvim_clients: Arc<DashMap<String, ConnectionRecord>>,
    prompt_recovery_grant: bool,
}

async fn probe_loop(task: ProbeTask) {
    let ProbeTask {
        record,
        client,
        nvim_clients,
        prompt_recovery_grant,
    } = task;
    let mut next = record.started() + FIRST_PROBE_DELAY;
    let mut candidate: Option<PromptCandidate> = None;
    let mut auto_blocked = false;
    let mut auto_decision_made = false;

    loop {
        if record.is_cancelled() {
            return;
        }
        let current = record.snapshot();
        if current.status == ExecutionStatus::Unavailable || current.status.is_terminal() {
            return;
        }
        sleep_until(next).await;
        if record.is_cancelled() {
            return;
        }
        let current = record.snapshot();
        if current.status == ExecutionStatus::Unavailable || current.status.is_terminal() {
            return;
        }

        let mode_result = client.get_editor_mode(PROBE_BUDGET).await;
        let mut now = Instant::now();
        let mut interval = PROBE_INTERVAL;
        match mode_result {
            Ok(mode) => {
                let interpretation = interpret_editor_mode(&mode.mode, mode.blocking);
                let kind = interpretation
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_mode")
                    .to_string();
                let requires_user_input = interpretation
                    .get("requires_user_input")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut sample = json!({
                    "status": "observed",
                    "source": "nvim_get_mode",
                    "sampled_at_ms": unix_ms(),
                    "mode": mode.mode,
                    "blocking": mode.blocking,
                    "interpretation": interpretation,
                });
                if mode.mode == "r" {
                    let matching = candidate.as_ref().is_some_and(|candidate| {
                        candidate.mode == mode.mode && candidate.blocking == mode.blocking
                    });
                    if !matching {
                        let plugin = observe_prompt(&client).await;
                        sample["plugin"] = plugin.summary();
                        now = Instant::now();
                        candidate = Some(PromptCandidate {
                            mode: mode.mode.clone(),
                            blocking: mode.blocking,
                            first_seen: now,
                            plugin,
                        });
                        record.apply_sample(sample, Some(ExecutionStatus::Running), None);
                        interval = CONFIRM_INTERVAL;
                    } else if now.saturating_duration_since(candidate.as_ref().unwrap().first_seen)
                        < CONFIRM_INTERVAL
                    {
                        record.apply_sample(sample, None, None);
                        interval = CONFIRM_INTERVAL;
                    } else {
                        let plugin = observe_prompt(&client).await;
                        now = Instant::now();
                        sample["plugin"] = plugin.summary();
                        let previous = candidate.as_ref().unwrap();
                        let stable = previous.plugin.stable_with(&plugin);
                        if !stable {
                            candidate = Some(PromptCandidate {
                                mode: mode.mode.clone(),
                                blocking: mode.blocking,
                                first_seen: now,
                                plugin,
                            });
                            record.apply_sample(sample, Some(ExecutionStatus::Running), None);
                            interval = CONFIRM_INTERVAL;
                        } else {
                            let identity = plugin.identity().cloned();
                            let plugin = plugin.clone();
                            candidate = Some(PromptCandidate {
                                mode: mode.mode.clone(),
                                blocking: mode.blocking,
                                first_seen: now,
                                plugin: plugin.clone(),
                            });
                            let observe_action = if record.interaction() == InteractionMode::Observe
                            {
                                Some(prompt_action(InteractionMode::Observe, &kind, false))
                            } else {
                                None
                            };
                            record.apply_sample(
                                sample,
                                Some(ExecutionStatus::WaitingForInput),
                                observe_action,
                            );
                            interval = CONFIRM_INTERVAL;

                            if record.interaction() == InteractionMode::AutoDismiss
                                && !auto_decision_made
                            {
                                auto_decision_made = true;
                                let decision = if record.is_cancelled() || !record.auto_allowed() {
                                    Some(refusal_action(
                                        "request_cancelled",
                                        "request_cancellation",
                                    ))
                                } else if !prompt_recovery_grant {
                                    Some(refusal_action(
                                        "server_grant_missing",
                                        "server_local_grant",
                                    ))
                                } else if auto_blocked {
                                    Some(refusal_action("probe_timeout", "probe"))
                                } else if !connection_current(&nvim_clients, &client, &record) {
                                    Some(refusal_action("connection_changed", "connection"))
                                } else {
                                    match &plugin {
                                        PluginPromptState::Missing => {
                                            Some(refusal_action("plugin_missing", "target_plugin"))
                                        }
                                        PluginPromptState::Incompatible => Some(refusal_action(
                                            "plugin_incompatible",
                                            "target_plugin",
                                        )),
                                        PluginPromptState::Error => {
                                            Some(refusal_action("plugin_error", "target_plugin"))
                                        }
                                        PluginPromptState::Ready { granted: false, .. } => Some(
                                            refusal_action("plugin_grant_missing", "target_plugin"),
                                        ),
                                        PluginPromptState::Ready { granted: true, .. } => None,
                                    }
                                };
                                if let Some(action) = decision {
                                    record.set_action_once(action);
                                } else if let Some(identity) = identity {
                                    let snapshot = record.snapshot();
                                    if !snapshot.status.is_terminal()
                                        && snapshot.status != ExecutionStatus::Unavailable
                                        && !record.is_cancelled()
                                    {
                                        let in_flight = json!({
                                            "attempted": true,
                                            "performed": false,
                                            "reason": "consume_in_flight",
                                            "source": "plugin_guarded_consume",
                                            "prompt": {
                                                "mode": identity.get("mode"),
                                                "blocking": identity.get("blocking"),
                                                "input_seq": identity.get("input_seq"),
                                            },
                                        });
                                        record.set_action_once(in_flight);
                                        let result_action =
                                            consume_prompt(&client, &identity).await;
                                        record.update_action_result(result_action);
                                    }
                                }
                            }
                        }
                    }
                } else {
                    candidate = None;
                    let status = if requires_user_input {
                        ExecutionStatus::WaitingForInput
                    } else {
                        ExecutionStatus::Running
                    };
                    let action = requires_user_input.then(|| {
                        if record.interaction() == InteractionMode::Observe {
                            prompt_action(InteractionMode::Observe, &kind, false)
                        } else if kind == "hit_enter_candidate" {
                            prompt_action(InteractionMode::AutoDismiss, &kind, false)
                        } else {
                            refusal_action("not_hit_enter", "guarded_dismiss")
                        }
                    });
                    record.apply_sample(sample, Some(status), action);
                    interval = PROBE_INTERVAL;
                }
            }
            Err(NeovimError::Timeout(message)) => {
                candidate = None;
                auto_blocked = true;
                let sample = json!({
                    "status": "unknown",
                    "source": "nvim_get_mode",
                    "sampled_at_ms": unix_ms(),
                    "reason": "probe_timeout",
                    "message": message,
                });
                record.apply_sample(sample, None, None);
            }
            Err(error) => {
                candidate = None;
                let sample = json!({
                    "status": "unknown",
                    "source": "nvim_get_mode",
                    "sampled_at_ms": unix_ms(),
                    "reason": error.kind(),
                });
                record.apply_sample(sample, None, None);
            }
        }
        let _ = now;
        next = Instant::now() + interval;
    }
}

fn connection_current(
    nvim_clients: &DashMap<String, ConnectionRecord>,
    client: &SharedNeovimClient,
    record: &ExecutionRecord,
) -> bool {
    client.is_alive()
        && nvim_clients
            .get(record.connection_id())
            .is_some_and(|entry| entry.value().generation == record.generation())
}

fn refusal_action(reason: &str, source: &str) -> Value {
    json!({
        "attempted": false,
        "performed": false,
        "reason": reason,
        "source": source,
    })
}

fn prompt_action(interaction: InteractionMode, kind: &str, auto_candidate_allowed: bool) -> Value {
    match interaction {
        InteractionMode::Observe => json!({
            "attempted": false,
            "performed": false,
            "reason": "observation_only",
            "source": "observe",
        }),
        InteractionMode::AutoDismiss => {
            let reason = if kind != "hit_enter_candidate" {
                "not_hit_enter"
            } else if auto_candidate_allowed {
                "manual_required"
            } else {
                "auto_dismiss_unavailable"
            };
            refusal_action(reason, "guarded_dismiss")
        }
    }
}

fn set_terminal(
    inner: &mut SnapshotInner,
    status: ExecutionStatus,
    error_type: &str,
    message: &str,
) {
    inner.status = status;
    inner.error = Some(json!({
        "error_type": error_type,
        "message": message,
    }));
    inner.error_type = Some(error_type.to_string());
}

fn bounded_message(message: &str, max_bytes: usize) -> String {
    if message.len() <= max_bytes {
        return message.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[truncated]", &message[..end])
}

fn serialized_fits(value: &Value, max_bytes: usize) -> bool {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len() <= max_bytes)
        .unwrap_or(false)
}

/// One formatted RPC value plus optional automatic-fallback metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct FormattedResult {
    pub value: Value,
    pub result_format: Option<&'static str>,
    pub fallback_reason: Option<&'static str>,
}

/// Convert one original RPC value using the same formats for legacy and
/// monitored `exec_lua`. Automatic mode keeps the original RPC value for a
/// Debug fallback when JSON conversion fails; strict JSON returns the error.
pub fn format_result(value: &rmpv::Value, format: ResultFormat) -> Result<FormattedResult, String> {
    match format {
        ResultFormat::Debug => Ok(FormattedResult {
            value: json!(format!("{:?}", value)),
            result_format: None,
            fallback_reason: None,
        }),
        ResultFormat::Json => convert_nvim_value_to_json(value.clone())
            .map(|value| FormattedResult {
                value,
                result_format: None,
                fallback_reason: None,
            })
            .map_err(|error| format!("Failed to convert Lua result to JSON: {error}")),
        ResultFormat::Auto => match convert_nvim_value_to_json(value.clone()) {
            Ok(value) => Ok(FormattedResult {
                value,
                result_format: None,
                fallback_reason: None,
            }),
            Err(error) => Ok(FormattedResult {
                value: json!(format!("{:?}", value)),
                result_format: Some("debug"),
                fallback_reason: Some(fallback_reason(&error)),
            }),
        },
    }
}

/// Finite category for an automatic conversion fallback; never includes the
/// original value.
fn fallback_reason(error: &NeovimError) -> &'static str {
    let NeovimError::Api(message) = error else {
        return "conversion_error";
    };
    match message.as_str() {
        "Binary values not supported" => "binary_value",
        "Invalid UTF-8 string" | "Invalid UTF-8 key" => "invalid_utf8",
        "Map keys must be strings" => "non_string_key",
        "Invalid float value" => "non_finite_float",
        "Integer value out of range" => "integer_out_of_range",
        "Extension values not supported" => "extension_value",
        _ => "conversion_error",
    }
}

fn unix_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// Wait for a revision newer than `after_revision` or a terminal state.
/// When `after_revision` is omitted, returns the current snapshot immediately.
pub async fn wait_for_execution(
    record: &Arc<ExecutionRecord>,
    after_revision: Option<u64>,
    wait_ms: Option<u64>,
) -> ExecutionSnapshot {
    let current = record.snapshot();
    let Some(after_revision) = after_revision else {
        return current;
    };
    if current.revision > after_revision
        || current.status.is_terminal()
        || current.status == ExecutionStatus::Unavailable
    {
        return current;
    }
    let wait_limit = Duration::from_millis(wait_ms.unwrap_or(0).min(MAX_STATUS_WAIT_MS));
    if wait_limit.is_zero() {
        return current;
    }
    let now = Instant::now();
    let wait_deadline = now + wait_limit;
    let effective_deadline = if record.deadline() < wait_deadline {
        record.deadline()
    } else {
        wait_deadline
    };
    let mut rx = record.subscribe();
    loop {
        let snapshot = record.snapshot();
        if snapshot.revision > after_revision
            || snapshot.status.is_terminal()
            || snapshot.status == ExecutionStatus::Unavailable
        {
            return snapshot;
        }
        let now = Instant::now();
        if now >= effective_deadline {
            // Give the owning task a narrow chance to publish the deadline
            // terminal state before returning the last known snapshot.
            if now >= record.deadline() && !snapshot.status.is_terminal() {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let snapshot = record.snapshot();
                if snapshot.status.is_terminal() || snapshot.status == ExecutionStatus::Unavailable
                {
                    return snapshot;
                }
            }
            return snapshot;
        }
        tokio::select! {
            changed = rx.changed() => {
                if changed.is_err() {
                    return record.snapshot();
                }
            }
            _ = sleep_until(effective_deadline) => {
                let snapshot = record.snapshot();
                if snapshot.revision > after_revision
                    || snapshot.status.is_terminal()
                    || snapshot.status == ExecutionStatus::Unavailable
                {
                    return snapshot;
                }
                return snapshot;
            }
        }
    }
}

/// Structured error for any unknown, expired, invalidated or cross-session ID.
pub fn execution_unavailable(connection_id: &str, execution_id: &str, reason: &str) -> McpError {
    McpError::invalid_request(
        format!("execution {execution_id} is unavailable: {reason}"),
        Some(json!({
            "error_type": "execution_unavailable",
            "connection_id": connection_id,
            "execution_id": execution_id,
            "reason": reason,
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_action(reason: &str) -> Value {
        json!({
            "attempted": false,
            "performed": false,
            "reason": reason,
            "source": "observe",
        })
    }

    #[tokio::test(start_paused = true)]
    async fn test_reservation_is_exclusive_per_target_and_capacity_prunes_expired() {
        let registry = ExecutionRegistry::new();
        let now = Instant::now();

        let first = registry
            .reserve(
                "conn",
                1,
                InteractionMode::Observe,
                now,
                Duration::from_secs(60),
            )
            .expect("first reservation");
        let active = match registry.reserve(
            "conn",
            1,
            InteractionMode::Observe,
            now,
            Duration::from_secs(60),
        ) {
            Ok(_) => panic!("same target must not admit a second active execution"),
            Err(error) => error,
        };
        assert_eq!(active.kind, "execution_active");

        // Another generation is a different target and may run concurrently.
        let other_generation = registry
            .reserve(
                "conn",
                2,
                InteractionMode::Observe,
                now,
                Duration::from_secs(60),
            )
            .expect("different generation");

        registry.complete(&first, |inner| {
            inner.status = ExecutionStatus::Succeeded;
            inner.result = Some(json!("one"));
        });
        registry.complete(&other_generation, |inner| {
            inner.status = ExecutionStatus::Succeeded;
            inner.result = Some(json!("two"));
        });
        // Completing again is ignored: only one terminal transition is kept.
        registry.complete(&first, |inner| {
            inner.status = ExecutionStatus::LuaError;
            inner.result = Some(json!("overwrite"));
        });
        assert_eq!(first.snapshot().status, ExecutionStatus::Succeeded);
        assert_eq!(first.snapshot().result, Some(json!("one")));

        let mut records = vec![first, other_generation];
        for generation in 3..=MAX_RECORDS_PER_SESSION as u64 {
            let record = registry
                .reserve(
                    "conn",
                    generation,
                    InteractionMode::Observe,
                    Instant::now(),
                    Duration::from_secs(60),
                )
                .expect("fill reservation");
            registry.complete(&record, |inner| {
                inner.status = ExecutionStatus::Succeeded;
                inner.result = Some(json!(generation));
            });
            records.push(record);
        }
        let full = match registry.reserve(
            "conn",
            99,
            InteractionMode::Observe,
            Instant::now(),
            Duration::from_secs(60),
        ) {
            Ok(_) => panic!("capacity must reject a seventeenth record"),
            Err(error) => error,
        };
        assert_eq!(full.kind, "capacity_exhausted");

        // Terminal records expire after five minutes; capacity comes back.
        tokio::time::advance(TERMINAL_RETENTION + Duration::from_millis(1)).await;
        let old_id = records[0].execution_id().to_string();
        assert!(registry.lookup(&old_id).is_none());
        let fresh = registry
            .reserve(
                "conn",
                99,
                InteractionMode::Observe,
                Instant::now(),
                Duration::from_secs(60),
            )
            .expect("expired records freed capacity");
        registry.complete(&fresh, |inner| inner.status = ExecutionStatus::Succeeded);
        assert!(registry.list("conn", 3).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn test_fallback_metadata_is_cleared_and_absent_from_list_entries() {
        let registry = ExecutionRegistry::new();
        let record = registry
            .reserve(
                "conn",
                1,
                InteractionMode::Observe,
                Instant::now(),
                Duration::from_secs(60),
            )
            .expect("reservation");
        registry.complete(&record, |inner| {
            inner.status = ExecutionStatus::Succeeded;
            inner.result = Some(json!("Binary([1])"));
            inner.result_format = Some("debug".to_string());
            inner.fallback_reason = Some("binary_value".to_string());
        });
        let payload = record.response_payload(record.snapshot());
        assert_eq!(payload["result_format"], "debug");
        assert_eq!(payload["fallback_reason"], "binary_value");
        let listed = record.list_entry();
        assert!(listed.get("result").is_none());
        assert!(listed.get("result_format").is_none());
        assert!(listed.get("fallback_reason").is_none());
        record.mark_unavailable("invalidated");
        let cleared = record.response_payload(record.snapshot());
        assert!(cleared.get("result").is_none());
        assert!(cleared.get("result_format").is_none());
        assert!(cleared.get("fallback_reason").is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn test_waiters_wake_on_revision_and_do_not_miss_updates() {
        let registry = ExecutionRegistry::new();
        let record = registry
            .reserve(
                "conn",
                1,
                InteractionMode::Observe,
                Instant::now(),
                Duration::from_secs(60),
            )
            .expect("reservation");
        let wait_start = record.snapshot().revision;

        let waiter = {
            let record = Arc::clone(&record);
            tokio::spawn(
                async move { wait_for_execution(&record, Some(wait_start), Some(5_000)).await },
            )
        };
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(!waiter.is_finished());

        record.apply_sample(
            json!({
                "status": "observed",
                "source": "nvim_get_mode",
                "mode": "r",
                "blocking": false,
                "interpretation": { "kind": "hit_enter_candidate" },
            }),
            Some(ExecutionStatus::WaitingForInput),
            Some(test_action("observation_only")),
        );
        let snapshot = waiter.await.expect("waiter task");
        assert_eq!(snapshot.status, ExecutionStatus::WaitingForInput);
        assert_eq!(snapshot.action["reason"], "observation_only");
        assert!(snapshot.revision > wait_start);

        // A result written before a new subscription is still returned
        // immediately for a newer revision request.
        registry.complete(&record, |inner| {
            inner.status = ExecutionStatus::Succeeded;
            inner.result = Some(json!({"value": 7}));
            inner.result_format = Some("debug".to_string());
            inner.fallback_reason = Some("binary_value".to_string());
        });
        let after = record.snapshot().revision - 1;
        let immediate = wait_for_execution(&record, Some(after), Some(1_000)).await;
        assert_eq!(immediate.status, ExecutionStatus::Succeeded);
        assert_eq!(immediate.result, Some(json!({"value": 7})));
        assert_eq!(immediate.result_format.as_deref(), Some("debug"));
        assert_eq!(immediate.fallback_reason.as_deref(), Some("binary_value"));

        // Same-mode samples refresh the evidence timestamp without spurious
        // revision bumps that would wake waiters.
        let stable = record.snapshot().revision;
        record.apply_sample(
            json!({"status": "observed", "mode": "n", "blocking": false}),
            Some(ExecutionStatus::Running),
            None,
        );
        assert_eq!(record.snapshot().revision, stable);
    }

    #[tokio::test(start_paused = true)]
    async fn test_status_wait_stops_at_original_deadline() {
        let registry = ExecutionRegistry::new();
        let started = Instant::now();
        let record = registry
            .reserve(
                "conn",
                1,
                InteractionMode::Observe,
                started,
                Duration::from_millis(1_000),
            )
            .expect("reservation");
        let mut waiter = tokio::spawn({
            let record = Arc::clone(&record);
            async move { wait_for_execution(&record, Some(1), Some(MAX_STATUS_WAIT_MS)).await }
        });

        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(
            !waiter.is_finished(),
            "waiter must not finish before original deadline"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        let snapshot = tokio::time::timeout(Duration::from_millis(100), &mut waiter)
            .await
            .expect("waiter ends near the original deadline")
            .expect("waiter task");
        assert_eq!(snapshot.status, ExecutionStatus::Running);
        assert!(started.elapsed() >= Duration::from_millis(1_000));
    }

    #[tokio::test(start_paused = true)]
    async fn test_revocation_and_invalidation_clear_retained_output() {
        let registry = ExecutionRegistry::new();
        let record = registry
            .reserve(
                "conn",
                1,
                InteractionMode::AutoDismiss,
                Instant::now(),
                Duration::from_secs(60),
            )
            .expect("reservation");
        crate::server::execution::InitialRequestGuard::new(Arc::clone(&record)).disarm();
        record.set_action_once(test_action("manual_required"));
        record.revoke_auto("initial request cancelled");
        assert!(!record.auto_allowed());
        let snapshot = record.snapshot();
        assert_eq!(snapshot.action["performed"], false);
        // The action was already set, so revocation keeps the recorded refusal
        // but still removes permission to act later.

        registry.complete(&record, |inner| {
            inner.status = ExecutionStatus::Succeeded;
            inner.result = Some(json!("secret-result"));
            inner.result_format = Some("debug".to_string());
            inner.fallback_reason = Some("binary_value".to_string());
            inner.editor = Some(json!({"mode": "r"}));
        });
        registry.invalidate_connection("conn", Some(1));
        assert!(registry.lookup(record.execution_id()).is_none());
        let snapshot = record.snapshot();
        assert_eq!(snapshot.status, ExecutionStatus::Unavailable);
        assert!(snapshot.result.is_none());
        assert!(snapshot.result_format.is_none());
        assert!(snapshot.fallback_reason.is_none());
        assert!(snapshot.editor.is_none());
        assert_eq!(
            snapshot.action["reason"],
            "connection was removed or replaced"
        );

        // Dropping the initial request guard while armed revokes auto before
        // any automatic action can run.
        let pending = registry
            .reserve(
                "conn",
                2,
                InteractionMode::AutoDismiss,
                Instant::now(),
                Duration::from_secs(60),
            )
            .expect("second reservation");
        assert!(pending.auto_allowed());
        drop(InitialRequestGuard::new(Arc::clone(&pending)));
        assert!(!pending.auto_allowed());
        assert_eq!(
            pending.snapshot().action["reason"],
            "initial request was cancelled before it received the identifier"
        );
    }

    #[test]
    fn test_lua_module_load_hint_samples_and_truncation() {
        let hint = lua_module_load_hint(
            "Lua execution failed: Error processing request: 0 - 'Lua: loop or previous error loading module 'demo.mod''",
        )
        .expect("matching signature");
        assert_eq!(hint["type"], LUA_MODULE_LOAD_FAILED);
        assert_eq!(hint["module"], "demo.mod");
        let advice = hint["advice"].as_str().expect("advice");
        assert!(advice.contains("first failing"), "{advice}");
        assert!(advice.contains("dependency initialization"), "{advice}");
        assert!(advice.contains("circular require"), "{advice}");

        // Uncertain or oversized module names are omitted, never guessed.
        for message in [
            "loop or previous error loading module 'unterminated",
            "loop or previous error loading module ''",
            "loop or previous error loading module 'bad\nname'",
            &format!(
                "loop or previous error loading module '{}'",
                "a".repeat(MAX_HINT_MODULE_CHARS + 1)
            ),
        ] {
            let hint = lua_module_load_hint(message).expect("signature with uncertain module");
            assert_eq!(hint["type"], LUA_MODULE_LOAD_FAILED);
            assert!(hint.get("module").is_none(), "{message}: {hint}");
        }

        let multibyte = format!(
            "{} loop or previous error loading module '中文模块'",
            "é".repeat(4096)
        );
        let hint = lua_module_load_hint(&multibyte).expect("multibyte message");
        assert_eq!(hint["module"], "中文模块");

        let huge = format!(
            "{} loop or previous error loading module 'x'",
            "中文".repeat(40_000)
        );
        let bounded = bounded_message(&huge, 64 * 1024);
        assert!(bounded.ends_with("…[truncated]"), "{bounded:.40}");
        assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
        let _ = lua_module_load_hint(&bounded);

        for message in [
            "Lua execution failed: syntax error near '='",
            "module 'missing' not found:",
            "Timeout: no answer within 50 ms",
            "Conversion error: Invalid UTF-8 string",
            "loop or previous error",
            "",
        ] {
            assert!(
                lua_module_load_hint(message).is_none(),
                "{message} must not trigger the hint"
            );
        }
    }

    #[test]
    fn test_result_format_and_size_limit_helpers() {
        let map = rmpv::Value::Map(vec![(rmpv::Value::from("n"), rmpv::Value::from(7))]);
        let debug = format_result(&map, ResultFormat::Debug).expect("debug format");
        assert!(
            debug
                .value
                .as_str()
                .is_some_and(|text| text.contains("Map"))
        );
        assert!(debug.result_format.is_none());
        assert!(debug.fallback_reason.is_none());
        let json_value = format_result(&map, ResultFormat::Json).expect("json format");
        assert_eq!(json_value.value, json!({"n": 7}));
        let auto_value = format_result(&map, ResultFormat::Auto).expect("auto format");
        assert_eq!(auto_value.value, json!({"n": 7}));
        assert!(auto_value.result_format.is_none());
        assert!(auto_value.fallback_reason.is_none());

        // Primitives, arrays, nested maps and nil keep JSON semantics in auto.
        for (raw, expected) in [
            (rmpv::Value::from("line1\nline2"), json!("line1\nline2")),
            (rmpv::Value::from(true), json!(true)),
            (
                rmpv::Value::Array(vec![rmpv::Value::from(1), rmpv::Value::from("x")]),
                json!([1, "x"]),
            ),
            (
                rmpv::Value::Map(vec![(
                    rmpv::Value::from("health"),
                    rmpv::Value::Map(vec![(
                        rmpv::Value::from("backend"),
                        rmpv::Value::from("s2t"),
                    )]),
                )]),
                json!({"health": {"backend": "s2t"}}),
            ),
            (rmpv::Value::Nil, Value::Null),
        ] {
            let result = format_result(&raw, ResultFormat::Auto).expect("auto value");
            assert_eq!(result.value, expected);
            assert!(result.result_format.is_none());
            assert!(result.fallback_reason.is_none());
        }

        // Conversion failures: strict JSON errors; auto keeps Debug text with
        // a finite reason and never includes the original value.
        let binary = rmpv::Value::Binary(vec![1, 2, 3]);
        let strict = format_result(&binary, ResultFormat::Json).expect_err("strict json");
        assert!(strict.contains("Failed to convert Lua result to JSON"));
        let fallback = format_result(&binary, ResultFormat::Auto).expect("auto fallback");
        assert_eq!(fallback.result_format, Some("debug"));
        assert_eq!(fallback.fallback_reason, Some("binary_value"));
        assert!(
            fallback
                .value
                .as_str()
                .is_some_and(|text| text.contains("Binary"))
        );
        let debug_binary = format_result(&binary, ResultFormat::Debug).expect("debug");
        assert_eq!(fallback.value, debug_binary.value);
        assert!(debug_binary.result_format.is_none());

        // Invalid UTF-8 strings and keys, non-string keys, non-finite floats
        // and extension values each have a distinct finite category.
        assert_eq!(
            fallback_reason(&NeovimError::Api("Invalid UTF-8 string".to_string())),
            "invalid_utf8"
        );
        assert_eq!(
            fallback_reason(&NeovimError::Api("Invalid UTF-8 key".to_string())),
            "invalid_utf8"
        );
        assert_eq!(
            fallback_reason(&NeovimError::Api("Integer value out of range".to_string())),
            "integer_out_of_range"
        );
        let non_string_key = rmpv::Value::Map(vec![(rmpv::Value::from(1), rmpv::Value::from(2))]);
        assert_eq!(
            format_result(&non_string_key, ResultFormat::Auto)
                .expect("auto")
                .fallback_reason,
            Some("non_string_key")
        );
        let non_finite = rmpv::Value::F64(f64::NAN);
        assert_eq!(
            format_result(&non_finite, ResultFormat::Auto)
                .expect("auto")
                .fallback_reason,
            Some("non_finite_float")
        );
        let extension = rmpv::Value::Ext(1, vec![2]);
        assert_eq!(
            format_result(&extension, ResultFormat::Auto)
                .expect("auto")
                .fallback_reason,
            Some("extension_value")
        );
        assert!(format_result(&extension, ResultFormat::Json).is_err());

        assert!(serialized_fits(&json_value.value, MAX_RESULT_BYTES));
        let huge = Value::String("x".repeat(MAX_RESULT_BYTES + 1));
        assert!(!serialized_fits(&huge, MAX_RESULT_BYTES));
        let exact = Value::String("x".repeat(MAX_RESULT_BYTES - 2));
        let exact_bytes = serde_json::to_vec(&exact).expect("serialize exact");
        assert_eq!(exact_bytes.len(), MAX_RESULT_BYTES);
        assert!(serialized_fits(&exact, MAX_RESULT_BYTES));

        // The 1 MiB boundary applies to the Debug fallback value itself.
        let base = rmpv::Value::Map(vec![
            (rmpv::Value::from(1), rmpv::Value::from(2)),
            (rmpv::Value::from("pad"), rmpv::Value::from("")),
        ]);
        let base_fallback = format_result(&base, ResultFormat::Auto).expect("fallback");
        assert_eq!(base_fallback.result_format, Some("debug"));
        assert_eq!(base_fallback.fallback_reason, Some("non_string_key"));
        let base_len = serde_json::to_vec(&base_fallback.value)
            .expect("serialize base fallback")
            .len();
        let pad = MAX_RESULT_BYTES - base_len;
        let exact_raw = rmpv::Value::Map(vec![
            (rmpv::Value::from(1), rmpv::Value::from(2)),
            (rmpv::Value::from("pad"), rmpv::Value::from("x".repeat(pad))),
        ]);
        let exact_fallback = format_result(&exact_raw, ResultFormat::Auto).expect("fallback");
        assert_eq!(exact_fallback.result_format, Some("debug"));
        assert_eq!(
            serde_json::to_vec(&exact_fallback.value).unwrap().len(),
            MAX_RESULT_BYTES
        );
        assert!(serialized_fits(&exact_fallback.value, MAX_RESULT_BYTES));

        let over_raw = rmpv::Value::Map(vec![
            (rmpv::Value::from(1), rmpv::Value::from(2)),
            (
                rmpv::Value::from("pad"),
                rmpv::Value::from("x".repeat(pad + 1)),
            ),
        ]);
        let over_fallback = format_result(&over_raw, ResultFormat::Auto).expect("fallback");
        assert_eq!(over_fallback.result_format, Some("debug"));
        assert_eq!(
            serde_json::to_vec(&over_fallback.value).unwrap().len(),
            MAX_RESULT_BYTES + 1
        );
        assert!(!serialized_fits(&over_fallback.value, MAX_RESULT_BYTES));
    }
}
